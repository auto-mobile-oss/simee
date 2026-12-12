# A GDB stub in emu: debugging an unmodified Android guest, then running it backwards

emu owns every vCPU of an Android device, so it can do what a JTAG probe does for a board:
stop the machine, read and write registers and memory, plant breakpoints and watchpoints, and
step one instruction, with nothing installed in the guest. This page researches a GDB remote
serial protocol (RSP) stub inside emu that gdb and lldb attach to, and what it would take to add
reverse execution on top of deterministic replay (#2287) and snapshots (#173).

Status (2026-12-08): research, plus the backend-free half of phase 1 (#2569, `crates/emu-vmm/src/gdb/`):
the `gdbstub` `Target` over a `Debuggee` trait a hypervisor backend implements, the VM-wide software
breakpoint table, ESR decoding, and protocol tests on a fake backend. Waiting on #2568 (emu-hvf's
debug traps and registers): the HVF `Debuggee` and its mailbox at the gate, re-injecting a guest
exception, V0-V31, the `-gdb`/`-gdb-wait`/`-qemu -s -S` flags and the listener. Nothing has run
against a real guest. Everything else here is unbuilt. No number on this page is measured;
the items that need one are under "Not yet measured".

## Who it serves

- **Kernel and driver developers.** A GKI kernel on emu's board (`docs/reference/stock-board.md`)
  is the same kernel a phone runs, minus vendor modules. A stub gives them `hbreak start_kernel`,
  a stop inside a virtio driver's probe, a watchpoint on a corrupted field, and the kernel's own
  gdb scripts (`lx-dmesg`, `lx-symbols`), without kgdb in the guest or a serial line.
- **Native crash triage.** A tombstone says where a process died, not who wrote the bad value.
  A host-side watchpoint on that address catches the writer, in user space or in the kernel.
  The stock path for app code stays `lldb-server` over adb (what Android Studio uses); the stub
  is the native path that also sees the kernel, early boot and a hung guest that adb can't reach.
- **Security research.** Researchers stop, read and patch guests under QEMU's TCG today; a stub
  on Hypervisor.framework or KVM runs the guest at hardware speed between stops.
- **simee's own VMM work.** Board bring-up (`crates/emu-vmm/src/board.rs`), the x86 machine
  model (`crates/emu-vmm/src/x86/`), guest hangs where today the only evidence is
  `emu -verbose`'s exit counts and the profiler's samples (`docs/research/vm-profiler.md`).
  A stop with registers and a backtrace replaces guessing from `console.log`.

## Prior art

- **The `gdbstub` crate** ([docs.rs](https://docs.rs/gdbstub/latest/gdbstub/), 0.7.10, MIT or
  Apache-2.0). Protocol only, `no_std`-capable (`default-features = false`), with a `Target` trait
  the VMM implements and optional extensions: base register and memory access, single- and
  multi-thread resume, software and hardware breakpoints, read/write/access watchpoints,
  `monitor` commands, memory maps, and reverse step and continue
  ([`ReverseCont`, `ReverseStep`](https://docs.rs/gdbstub/latest/gdbstub/target/ext/base/reverse_exec/index.html)).
  It drives the session either with `run_blocking` on a spare thread or with
  `GdbStubStateMachine`, fed bytes as they arrive. `gdbstub_arch`
  ([docs.rs](https://docs.rs/gdbstub_arch/latest/gdbstub_arch/), 0.3.3) ships an `aarch64`
  and an `x86` module. The [README](https://github.com/daniel5151/gdbstub) lists crosvm,
  Firecracker, cloud-hypervisor and OpenVMM among its users, and lists lldb's protocol
  extensions as an open question rather than supported.
- **crosvm** ([book](https://crosvm.dev/book/running_crosvm/advanced_usage.html),
  [`src/crosvm/gdb.rs`](https://github.com/google/crosvm/blob/main/src/crosvm/gdb.rs)).
  `--gdb <port>` with an uncompressed `vmlinux`, x86_64 and AArch64. A gdb thread owns the TCP
  connection and sends `VcpuControl::Debug(...)` requests to the vCPU threads over channels,
  because register access happens on the vCPU's own thread; vCPUs report
  `VcpuDebugStatus::HitBreakPoint` back. It is single-threaded to gdb ("We use the only one vCPU
  when GDB is enabled"), implements hardware breakpoints and single-step, and leaves software
  breakpoints to gdb writing `brk` into memory itself.
- **QEMU's gdbstub** (`-s` is `-gdb tcp::1234`, `-S` waits for the debugger;
  [docs/system/gdb.rst](https://qemu.googlesource.com/qemu/+/a2a63c4abd52f4e3ff4046dcb67fe44ebf0bb8de/docs/system/gdb.rst)).
  Its Hypervisor.framework support on Apple silicon landed in 2023 as "hvf: add guest debugging
  handlers for Apple Silicon hosts"
  ([v4 patch](https://patchew.org/QEMU/20230403191600.43487-1-fcagnin@quarkslab.com/20230403191600.43487-3-fcagnin@quarkslab.com)).
  It is the closest model for emu's HVF backend: `MDSCR_EL1.SS` plus `PSTATE.SS` for
  single-step, `brk #0` (`0xd4200000`) for software breakpoints with unknown `BRK`s re-injected
  into the guest, DBGBVR/DBGBCR and DBGWVR/DBGWCR pairs for hardware ones, both
  `hv_vcpu_set_trap_debug_exceptions` and `hv_vcpu_set_trap_debug_reg_accesses` on while any
  debugging is active, and interrupt injection skipped while stepping (`SSTEP_NOIRQ`). The review
  thread found two multi-vCPU bugs worth not repeating: debug exceptions must trap on every vCPU,
  not only the one that set a breakpoint, and the breakpoint list must be VM-wide.
- **The stock Android emulator.** AOSP's kernel notes start it with `-qemu -s -S` and attach a
  prebuilt gdb to `:1234` with the matching `vmlinux`
  ([ANDROID-KERNEL.TXT](https://qemu-android.googlesource.com/qemu-android/+/12ac180a045960c2c91da72bac704da27e534591/docs/ANDROID-KERNEL.TXT)).
  Whether the current stock emulator's QEMU, on Apple silicon's HVF, carries the 2023 debug
  handlers was not checked. emu today parses `-qemu ...` and drops the whole tail into
  `Opts::ignored` (`apps/emu/src/args.rs`, the `"qemu"` arm of `parse`).
- **QEMU record/replay reverse debugging**
  ([replay.html](https://www.qemu.org/docs/master/system/replay.html)): `reverse-stepi` and
  `reverse-continue` load the nearest snapshot and replay forward, on TCG's `-icount` only.
- **rr** ([rr-project.org](https://rr-project.org/)) serves gdb reverse execution for a
  process tree, finding instructions again with hardware counters a VM rarely has.
  `docs/research/record-playback.md` ("Replay.io and rr") concluded that whole-machine
  determinism needs instruction counting, which neither Hypervisor.framework nor KVM gives emu.
- **Linux's gdb support** ([gdb-kernel-debugging](https://docs.kernel.org/process/debugging/gdb-kernel-debugging.html)):
  `CONFIG_GDB_SCRIPTS` for `vmlinux-gdb.py`, `CONFIG_DEBUG_INFO_REDUCED` off, and `nokaslr` on
  the command line when the base is randomized.
- **lldb** speaks gdb-remote as its client protocol and adds extensions (`qHostInfo`,
  `qRegisterInfo`, `jThreadsInfo`) with documented fallbacks to standard packets
  ([lldb-gdb-remote](https://lldb.llvm.org/resources/lldbgdbremote.html)); its `gdb-remote
  host:port` command attaches to a plain stub. Whether lldb's arm64 register handling and a
  `gdbstub`-crate stub agree without `qRegisterInfo` is untried.

## What simee has today

- **The seam.** `crates/emu-vmm/src/hv/mod.rs` documents what every backend exports:
  `Hypervisor::new`, `map_ram`, `create_gic`, `spi`, `serve_notifies`, `use_clock`,
  `use_profiler`, `start_vcpus`, and `ForceExit` (`crates/emu-vmm/src/vcpu.rs`). It sits above
  the run loop: each backend owns its loop (`hv/hvf.rs`, `hv/kvm.rs`, `hv/whpx.rs`) and shares
  MMIO dispatch, exit counters and the stop protocol in `vcpu.rs`. There is no debug method.
- **A hold.** The guest clock's `Gate` (`crates/emu-vmm/src/clock.rs`, #187) is passed by every
  vCPU before each entry; `Gate::hold` kicks them out and returns once none is in the guest
  (giving up after `HOLD_MAX`, 1 s, re-kicking every `REKICK`, 1 ms). The HVF loop passes it in
  `VcpuThread::run` (`hv/hvf.rs`). Holding with the clock frozen means guest time does not move
  while held (`docs/android.md` "Guest clock"). `Cpus::request_stop` (`vcpu.rs`) is terminal and
  not usable for a debugger stop.
- **Register access on the vCPU's thread.** Hypervisor.framework only allows a vCPU's calls from
  the thread that created it (`emu_hvf::Vcpu` is not `Send`, `crates/emu-hvf/src/hv.rs`).
  The profiler already solves this with a rendezvous: mark, kick with `hv_vcpus_exit`, and let
  each vCPU read its own registers when it comes out (`crates/emu-vmm/src/profile/hub.rs`,
  `VcpuThread::sample` in `hv/hvf.rs`, `docs/research/vm-profiler.md` "The Hypervisor.framework
  sampler"). A debugger needs the same shape, extended to writes.
- **Registers wrapped.** `emu_hvf::Vcpu::{reg, set_reg, sys_reg, set_sys_reg}` cover x0-x30,
  PC, CPSR, FPCR, FPSR and a handful of `SysReg`s (`MPIDR_EL1`, `SCTLR_EL1`, `TTBR0/1_EL1`,
  `TCR_EL1`, the vtimer's), now also `SP_EL0/1`, `ELR_EL1`, `SPSR_EL1`, `MDSCR_EL1`,
  `ID_AA64DFR0_EL1` and `SysReg::{dbgbvr, dbgbcr, dbgwvr, dbgwcr}(n)`, with
  `Vcpu::{simd_fp_reg, set_simd_fp_reg}` for the 32 `Q` registers and
  `Vcpu::{set_trap_debug_exceptions, set_trap_debug_reg_accesses}` (#2568). The SIMD setter takes
  its vector in `v0`, which stable Rust can't declare in an `extern` signature, so `ffi.rs` calls
  it through a small `asm!` shim. On KVM, `emu_kvm::Vcpu::{core_reg, set_core_reg}` cover
  x0-x30, SP, PC and PSTATE (`crates/emu-kvm/src/vcpu.rs`).
- **Exits.** `emu_hvf::Exit::Exception` carries `syndrome`, `virtual_address` and `ipa`
  (`crates/emu-hvf/src/hv.rs`); `VcpuThread::exception` handles data aborts, HVC/SMC, WFx and
  sysreg traps and faults the machine on any other class (`hv/hvf.rs`), so a guest `BRK` stops
  the device today. The sysreg arm already answers debug-register accesses as RAZ/WI. On KVM,
  `emu_kvm::Vcpu::run` maps any exit it doesn't know, a debug exit included, to `Exit::Other`.
- **Guest virtual memory.** `crates/emu-vmm/src/profile/mmu.rs` walks the EL1&0 stage-1 tables
  from TTBR0/TTBR1/TCR (`Translation::translate`) over a read-only `PhysMem`; `GuestRam` has
  `read` and `write` by IPA (`crates/emu-hvf/src/ram.rs`). gdb's `m`/`M` packets on virtual
  addresses are a translate then a `GuestRam` access, page by page.
- **Kernel symbols and KASLR.** emu writes a random `kaslr-seed` into every boot's device tree
  (`crates/emu-vmm/src/machine.rs`, `kaslr_seed: u64::from_le_bytes(random_bytes())`;
  `board.rs` writes it under `/chosen`). `sim_core::profile::kallsyms` reads kallsyms and moves a
  `System.map` by a slide (`Kallsyms::slid`, `address_of("_text")`).
- **KVM's gaps.** `hv/kvm.rs`'s `use_clock` and `use_profiler` are no-ops: its loop passes no
  gate and has no rendezvous. Both are prerequisites for a debugger on KVM.
- **Front ends.** emu's console has simee extensions `clock` and `profile`
  (`apps/emu/src/console.rs`); the API has `profile_vm` (`crates/sim-api/src/android.rs`).

## Design

### Transport and flags

- `emu -gdb <spec>`, with `<spec>` as QEMU's: `tcp::<port>` (bound to 127.0.0.1, never
  `0.0.0.0` as crosvm does) or `unix:<path>`. Default when given without a value: a Unix socket
  at `<avd>/simee/gdb.sock`, owner-only like `display.sock` (AGENTS.md: simee state lives in
  `<avd>/simee/`), so many devices on one host never race for port 1234. On Windows the socket
  goes through `sim_core::net`.
- `-gdb-wait` (QEMU's `-S`): power on vCPU 0 halted at the kernel's entry until gdb says
  `continue`, for `hbreak start_kernel` and earlier.
- Stock compatibility: recognize `-s` and `-S` inside the `-qemu` tail in `args.rs` as
  `-gdb tcp::1234` and `-gdb-wait`, and keep ignoring the rest, so AOSP's documented command
  works unchanged.
- At runtime: a console extension `gdb start [spec] | stop | status`, like `clock` and
  `profile`, and an API method (below). The running-instance file records the endpoint.
- One client at a time. A dropped connection removes the session's breakpoints and resumes the
  guest (crosvm sends `ResumeVcpus` at session end).

### Threads and the stop protocol

- One `gdb` thread runs `gdbstub` (`GdbStubStateMachine`, so the same thread can also poll a
  stop notification from the vCPUs). vCPU *n* is gdb thread *n + 1*, through
  `MultiThreadBase` and `MultiThreadResume` (crosvm limits itself to one vCPU; Android guests
  boot with several, so emu shouldn't).
- **Stop** (`^C`, or a vCPU hitting a breakpoint): the gdb thread calls `Gate::hold` with the
  guest clock frozen, so every vCPU parks at the gate before its next entry and guest time stops.
  A vCPU that took the debug exception reports its stop reason first, then parks.
- **Register access while stopped**: a per-vCPU debug mailbox serviced at the gate. The gdb
  thread posts a request (read all registers, write one, set debug state) and the parked vCPU
  thread answers it on its own thread, which is the only thread Hypervisor.framework accepts.
  This is the profiler hub's rendezvous turned into a request queue.
- **Memory access while stopped**: no vCPU involvement. The gdb thread translates with
  `profile::mmu::Translation` (using the stopped vCPU's TTBRs and TCR from its mailbox) and reads
  or writes `GuestRam` directly. A write to an unmapped or device address answers `E14` rather
  than reaching MMIO.
- **Resume** (`c`, `vCont`): release the gate. **Step** (`s`, `vCont;s:<tid>`): release only
  that vCPU with step armed, the others staying held, then hold it again on the step exit. The
  gate releases all vCPUs together today; a per-vCPU release is new.

### Phase 1: stop, registers, memory, software breakpoints

- Target: `gdbstub_arch::aarch64` registers (x0-x30, SP, PC, CPSR, V0-V31, FPSR, FPCR).
  `SP` is `SP_EL1` or `SP_EL0` by `PSTATE.SPSel` and EL.
- Software breakpoints: save the 4 bytes at the address, write `brk #0`, keep the table
  VM-wide. A `BRK` exit (ESR class `0x3c`) at an address in the table stops the machine; any
  other `BRK` (the kernel's `BUG()` and `WARN()` use `brk` immediates) is re-injected into the
  guest as QEMU does, so the kernel's own handler runs. Breakpoints are removed from memory while
  stopped and re-planted on resume, stepping off the current one first.
- On HVF, a `BRK` traps to EL2 only once `hv_vcpu_set_trap_debug_exceptions(true)` is on; on KVM,
  only with `KVM_GUESTDBG_ENABLE | KVM_GUESTDBG_USE_SW_BP` set through `KVM_SET_GUEST_DEBUG`
  ([KVM API 4.87](https://docs.kernel.org/virt/kvm/api.html)).
- A breakpoint on a user-space address in a file-backed page writes the shared physical page,
  so every process mapping that library sees it. Phase 1 documents this; phase 2's hardware
  breakpoints with context matching are the precise tool.
- `monitor kaslr` (`gdbstub`'s `monitor_cmd`) prints the KASLR slide.

### Phase 2: hardware breakpoints, watchpoints, single-step

- **HVF.** With `hv_vcpu_set_trap_debug_reg_accesses(true)` the guest's own reads and writes of
  `DBGBCR<n>_EL1`, `DBGBVR<n>_EL1`, `DBGWCR<n>_EL1`, `DBGWVR<n>_EL1` and `MDSCR_EL1` trap to
  emu (the SDK's `hv_vcpu.h` lists exactly these). emu keeps the guest's values in a shadow and
  writes the debugger's into the real registers (`HV_SYS_REG_DBGBVR0_EL1` is `0x8004` up to
  `DBGBVR15_EL1` at `0x807c`, `MDSCR_EL1` at `0x8012`, in `hv_vcpu_types.h`). Slot counts come
  from `ID_AA64DFR0_EL1` (`0xc028`). Both setters are per-vCPU and "must be called by the owning
  thread", so they go through the mailbox, on every vCPU, whenever any breakpoint exists.
- **Single-step**: set `MDSCR_EL1.SS` (bit 0) and `PSTATE.SS`, run, take the software-step
  exception (ESR class `0x32`), clear both. A step over an instruction emu emulates (an MMIO
  access, HVC, a trapped sysreg) completes in emu with `advance_pc`, so the stop is reported
  there without re-entering, as QEMU does.
- **KVM.** `KVM_SET_GUEST_DEBUG` with `KVM_GUESTDBG_USE_HW` and `kvm_guest_debug_arch`'s
  `dbg_bcr/bvr/wcr/wvr`, sized by `KVM_CAP_GUEST_DEBUG_HW_BPS` and `_HW_WPS`, and
  `KVM_GUESTDBG_SINGLESTEP` for a step; KVM keeps the guest's own debug state separate. Exits are
  `KVM_EXIT_DEBUG` with `kvm_debug_exit_arch` (`hsr`, `far`). `kvm-ioctls` 0.25 already has a
  safe `VcpuFd::set_guest_debug` and `VcpuExit::Debug` for aarch64.
- **Watchpoints** (ESR class `0x34`): the address is the exit's `virtual_address` on HVF and
  `far` on KVM. Arm watchpoints cover an aligned doubleword with a byte-select mask, or a
  power-of-two range with the mask field; the encoding (BAS, LSC, length to mask) is pure logic.
- **Process-scoped breakpoints**: a linked context-ID breakpoint (`DBGBCR.BT`) matches only
  when `CONTEXTIDR_EL1` holds a given value; arm64 Linux writes the PID there when
  `CONFIG_PID_IN_CONTEXTIDR` is set. Whether Android's GKI config sets it was not checked.
- WHPX (x86) waits until the x86 machine boots Android.

### Phase 3: reverse execution

gdb's `reverse-stepi` and `reverse-continue` map onto `gdbstub`'s `ReverseStep` and
`ReverseCont`, and QEMU shows the method: restore the nearest checkpoint, replay forward to the
target. emu would need two things it lacks:

1. **Checkpoints**: RAM, vCPU (with GIC), device and disk state saved and restored in seconds.
   That is #173, blocked on the renderer's snapshot support (`docs/roadmap-android.md`
   "Snapshots — blocked on the renderer"). A headless device without the GPU could checkpoint
   sooner.
2. **Deterministic replay to an exact instruction**: every nondeterministic input (interrupt
   arrival, device completions, timer reads) recorded and re-delivered at the same instruction.
   That is #2287's question, deferred by the owner on 2026-12-07. QEMU gets it from icount; rr
   from hardware counters. Hypervisor.framework gives the guest no PMU (`docs/android.md`
   "Performance notes": `ID_AA64DFR0_EL1.PMUVer` is 0) and has no public host counter of guest
   instructions. Two paths without a counter, both unmeasured: step every instruction with
   `MDSCR_EL1.SS` (exact, but each instruction is an exit), or deliver interrupts only at exits
   emu already takes (MMIO, WFI) on one vCPU, so replay needs no instruction position at all.

Until both exist, phase 3 offers checkpoint travel, not reverse stepping: `monitor checkpoint`
and `monitor restore <n>` over #173's snapshots, with a note that the run after a restore may
diverge. gdb's reverse commands answer "not supported" rather than something approximate.

### API and MCP surface

- `gdb_server {device, action: start|stop|status, transport?: unix|tcp, port?, wait?: bool}` on
  Android devices, answering the endpoint (`unix:<path>` or `tcp:127.0.0.1:<port>`) and a
  ready-to-paste `gdb` and `lldb` line. Not long-running: it starts a server and returns.
  New parameter names get types in `sim-api`'s `schema.rs`; `docs/mcp.md`'s table gets the row.
- Backends (AGENTS.md "two backends"): the stock path is `lldb-server` pushed and started over
  adb for a process, answering the same endpoint shape; the native path is emu's stub, which
  alone sees the kernel. `backend: auto` prefers native when the device runs on emu.
- Raw RSP over MCP helps an agent little; later methods built on the stub ("stop when this
  address is written and return the backtrace", reusing `profile::unwind`) would.

### Where `unsafe` goes

Per AGENTS.md, only the FFI crates get new `unsafe`:

- `crates/emu-hvf` (`ffi.rs` externs, safe wrappers on `Vcpu` in `hv.rs`, each with a
  `// SAFETY:` comment): `hv_vcpu_{get,set}_trap_debug_exceptions`,
  `hv_vcpu_{get,set}_trap_debug_reg_accesses`, `hv_vcpu_{get,set}_simd_fp_reg`. The new
  `SysReg` constants are plain data. If instruction-cache maintenance after planting a `BRK`
  proves necessary (below), its libkern call goes there too.
- `crates/emu-kvm`: `set_guest_debug` and `get_one_reg`/`set_one_reg` are safe in `kvm-ioctls`,
  so it needs an `Exit::Debug { hsr, far }` arm, `KVM_CAP_GUEST_DEBUG_HW_*` queries, and a
  `Vcpu::set_guest_debug` wrapper, with no new `unsafe` expected.
- `crates/emu-vmm` stays `unsafe`-free: the `Target` impl, mailbox, breakpoint table, debug
  register encoding and ESR decoding. Everything but the `hv/` glue goes in a new backend-free
  `gdb/` module that builds and tests on Linux, like `profile/` (`crates/emu-vmm/MAP.md`).
- `gdbstub` and `gdbstub_arch` enter root `[workspace.dependencies]` with
  `default-features = false` plus `std` (for `TcpStream`/`UnixStream` `Connection`s).

### Seam methods to add

| Method | HVF | KVM | Notes |
|---|---|---|---|
| `use_debugger(&Arc<Debugger>)` | new | new | binds the mailbox, like `use_profiler` |
| a gate pass on every entry | exists (`use_clock`) | missing | same work as KVM's `ClockBackend` |
| per-vCPU release from a hold | new in `clock::Gate` | new | single-step |
| debug state per vCPU (traps, DBG regs, SS) | new, on vCPU thread | `KVM_SET_GUEST_DEBUG` | through the mailbox |
| full register file incl. V0-V31, SP_ELx | partly wrapped | partly (core regs) | `gdbstub_arch::aarch64` layout |
| debug exits decoded | new arms in `exception` | new `Exit::Debug` | ESR classes `0x30`, `0x32`, `0x34`, `0x3c` |

## Testing without a device

- **Protocol**: drive the `Target` impl through `gdbstub` over an in-memory `Connection` with a
  fake backend (a `Vec<u8>` RAM, a register file, a scripted exit stream): attach, `g`, `m`
  across a page boundary, `Z0` then a scripted `BRK` exit, `vCont;s`, `^C` while running,
  disconnect removing breakpoints. Runs on every host, Windows included.
- **Pure logic**: DBGBCR/DBGWCR encodings for every length and alignment, the BRK table's
  plant/step-off/re-plant order, ESR decoding, a guest `BRK` not in the table re-injected, the
  KASLR slide from `_text`, all unit tests in `emu-vmm`'s `gdb/`.
- **A tiny guest**: a hand-assembled aarch64 blob (as `x86/probe.rs` builds an `/init`) that
  counts in a register, stores to a known address and loops; booted by `emu` on a Mac or an
  arm64 Linux host with `/dev/kvm`, then a `gdb-multiarch -batch` script sets a hardware
  breakpoint, a watchpoint and steps, checking register values. The Hive VM has no `/dev/kvm`
  and CI's Linux job is x86_64 (`crates/emu-kvm/src/x86_tests.rs`), so the KVM half needs an
  arm64 KVM runner; the HVF half runs on the self-hosted Mac.
- **A real kernel**: `-gdb-wait`, `hbreak start_kernel`, `continue`, `lx-dmesg` on an API 35 image.

## Kernel symbols and KASLR

- The image's `kernel-ranchu` has no debug info. The `Linux version` string carries the GKI build
  number; ci.android.com publishes `vmlinux` for GKI builds, and `kernel_debug_aarch64` for
  untrimmed ones ([GKI release builds](https://source.android.com/docs/core/architecture/kernel/gki-android15-6_6-release-builds)).
  Whether the emulator's own kernel builds publish a matching `vmlinux` was not checked.
- KASLR: under `-gdb`, either write `kaslr-seed` as 0 in the device tree (arm64 then has no seed
  from the bootloader, but may still randomize from `RNDR` where the CPU has it; to check), or
  append `nokaslr` to the command line, or leave it on and have `monitor kaslr` print the slide
  so gdb's `add-symbol-file vmlinux -o <slide>` lines up. The last keeps the guest unchanged.

## Risks

- **Time while halted.** With the clock frozen during a stop, the guest sees no jump. Without it
  (KVM today, whose clock is unbound), a long stop ends in hrtimers firing at once, soft-lockup
  and RCU-stall warnings, and possibly a watchdog reset. A step releases one vCPU: guest time then
  advances while others are held, which the clock model doesn't express yet.
- **vtimer offsets.** Each vCPU programs its offset at its own gate pass on HVF
  (`hv_vcpu_set_vtimer_offset` only works on the vCPU's thread, `clock.rs`); a vCPU released alone
  for a step must not run at a stale offset.
- **Interrupts during a step.** A pending timer interrupt makes a step land in the vector table,
  not on the next instruction. QEMU skips its own injection; with Hypervisor.framework's in-kernel
  GIC emu can't skip it, so it masks `PSTATE.I` for the step and restores it, which a step over
  `msr daifclr` must special-case.
- **Stop-the-world latency.** A stop waits for the slowest vCPU to leave the guest (bounded by
  `HOLD_MAX`); a vCPU in emu's host-side WFI wait is woken by the kick (`clock.rs` docs). The time
  from a breakpoint on one vCPU to all being held decides how far the others run on.
- **Instruction cache after a `BRK` write.** emu writes guest RAM from a host thread. Whether the
  guest fetches the new word without cache maintenance depends on the host CPU (`CTR_EL0.DIC` and
  `IDC`); if not, emu must clean and invalidate the line.
- **The guest's own debugging.** While emu owns the debug registers, in-guest debuggers
  (`lldb-server` hardware watchpoints, `perf` breakpoints) see their writes take no effect, as in
  QEMU. Emu must restore the guest's values when the session ends.
- **Security.** A stub is full control of the guest: loopback or an owner-only socket, never on
  by default.

## Not yet measured

- Latency from `^C` to every vCPU held, and from a breakpoint hit on one vCPU to the others held,
  for 1, 4 and 8 vCPUs on HVF.
- Cost of a single-step round trip on HVF and on KVM, and so the speed of a `stepi`-driven
  replay.
- Overhead of `hv_vcpu_set_trap_debug_exceptions(true)` on a guest with no breakpoints planted.
- Whether `RNDR` is present in emu's guests and randomizes the base with `kaslr-seed` 0.
- Whether lldb's `gdb-remote` works against a `gdbstub`-crate stub without lldb's extensions.

## Proposed issues

1. **emu: a GDB stub on the gdbstub crate, stop, registers, memory and software breakpoints.**
   Add `emu -gdb <spec>`, `-gdb-wait` and stock's `-qemu -s -S`, a backend-free `gdb/` module in
   emu-vmm with a per-vCPU mailbox at the guest clock's gate, and software breakpoints with
   unknown `BRK`s re-injected. HVF first, with protocol tests on a fake backend on every host.
   Depends on #187 (the gate, closed) and reuses #186's stage-1 walk.
2. **emu-hvf: debug traps, debug registers and SIMD registers on `Vcpu`.** Safe wrappers for
   `hv_vcpu_set_trap_debug_exceptions`, `hv_vcpu_set_trap_debug_reg_accesses` and
   `hv_vcpu_{get,set}_simd_fp_reg`, plus `SysReg` constants for DBGB/W[CV]R0-15, `MDSCR_EL1`,
   `SP_EL0/1`, `ELR_EL1`, `SPSR_EL1` and `ID_AA64DFR0_EL1`. All `unsafe` stays in this crate
   with `// SAFETY:` comments. Blocks issues 1 and 3.
3. **emu: hardware breakpoints, watchpoints and single-step through the stub.** Shadow the
   guest's debug registers, program the debugger's on every vCPU, add a per-vCPU release to
   `clock::Gate` for steps, and mask interrupts during a step. Measure stop latency and step cost
   for `docs/benchmarks.md`'s "Not yet measured". Depends on issues 1 and 2.
4. **emu-kvm: guest debug on arm64 KVM, and the gate in KVM's loop.** Map `KVM_EXIT_DEBUG` to an
   `Exit::Debug`, wrap `set_guest_debug` and the `KVM_CAP_GUEST_DEBUG_HW_*` queries, and make
   `hv/kvm.rs` pass the gate before each `KVM_RUN` (shared with KVM's `ClockBackend`, which
   `docs/android.md` "Guest clock" describes as missing). Needs an arm64 runner with `/dev/kvm`.
   Depends on issues 1 and 3.
5. **sim-api: a `gdb_server` method on Android devices, stock and native.** `start|stop|status`
   answering an endpoint and paste-ready gdb and lldb lines; the stock backend runs
   `lldb-server` over adb for a process, the native one starts emu's stub through the console.
   A CLI subcommand and the `docs/mcp.md` row follow. Depends on issue 1.
6. **docs: debugging the Android kernel under emu.** Finding the GKI build's `vmlinux`, the KASLR
   choice (`monitor kaslr` slide, `nokaslr`, or seed 0, after checking `RNDR`), `lx-*` scripts,
   and lldb's `gdb-remote`, verified on an API 35 image. Depends on issue 1.
7. **research: reverse execution of a device on checkpoints and replay.** Decide between
   step-counted replay and exit-aligned interrupt delivery for one vCPU, using #2287's findings,
   and wire `gdbstub`'s `ReverseStep`/`ReverseCont` only if one is exact. Until then, `monitor
   checkpoint` and `monitor restore` over snapshots. Depends on #2287 and #173.

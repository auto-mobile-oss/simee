# Hardware breakpoints for VMI tracing on Hypervisor.framework and KVM

Question (#2583): can debug-register breakpoints on kernel functions (`do_exit`, binder
transactions) be taken without writing guest memory, on Hypervisor.framework (HVF) and KVM; what
does a hit cost; and how visible is it to the guest? Written 2026-12-11. This is desk research:
nothing here ran on a guest, and the Hive host has no `/dev/kvm` and no Apple silicon. Every cost
is under "Not yet measured". The design it feeds is `docs/research/vm-introspection.md`; the debug
register plumbing is `docs/research/gdb-stub.md` phase 2 (#2568, #2569).

## Why a breakpoint at all

VMI's walks (`vm-introspection.md`) are reads: invisible to the guest, but they see state, not
events. Two walks a second apart show that a pid is gone, not when or why. A breakpoint on
`do_exit` gives the exit time and exit code; one on binder's transaction path gives who called
whom. The reader's rule is that it never writes guest memory, so a software breakpoint (`brk`
planted in kernel text) is out; it would also change the page the guest executes and checksums.

## What the architecture and the two APIs give

- **Arm debug state** has breakpoint registers `DBGBVR<n>_EL1`/`DBGBCR<n>_EL1` (address and
  control), watchpoint pairs `DBGWVR`/`DBGWCR`, and `MDSCR_EL1` (enable, single-step). A matching
  instruction fetch raises a breakpoint exception before the instruction executes. The count is
  implementation defined and read from `ID_AA64DFR0_EL1`.
- **KVM (arm64)**: `KVM_SET_GUEST_DEBUG` with `KVM_GUESTDBG_ENABLE | KVM_GUESTDBG_USE_HW` and the
  `kvm_guest_debug_arch` register arrays; the counts come from `KVM_CAP_GUEST_DEBUG_HW_BPS` and
  `_HW_WPS`; a hit exits with `KVM_EXIT_DEBUG` and the arch's `kvm_debug_exit_arch`; a protected
  VM gets `-EPERM` ([KVM API 4.87](https://docs.kernel.org/virt/kvm/api.html)). In the kernel,
  KVM routes debug exceptions to EL2 with `MDCR_EL2.TDE` and, while userspace uses the hardware,
  traps the guest's own debug register accesses with `MDCR_EL2.TDA`, switching to an external
  debug state so the guest cannot disturb it
  ([HW-assisted guest debug series](https://patches.linaro.org/project/linux-arm-kernel/patch/1434716630-18260-11-git-send-email-alex.bennee@linaro.org/),
  [`arch/arm64/kvm/debug.c`](https://sbexr.rabexc.org/latest/sources/29/5fc3aeafce290a.html)).
  `kvm-ioctls` already has `set_guest_debug` and `VcpuExit::Debug` (gdb-stub.md).
- **HVF**: `hv_vcpu_set_trap_debug_exceptions` routes the guest's debug exceptions to emu as
  exits, and `hv_vcpu_set_trap_debug_reg_accesses` traps the guest's reads and writes of the debug
  registers; the `DBG*` and `MDSCR_EL1` registers are settable through `hv_vcpu_set_sys_reg`.
  QEMU's HVF guest-debug patch uses exactly these for hardware breakpoints
  ([v4 patch](https://patchew.org/QEMU/20230403191600.43487-1-fcagnin@quarkslab.com/20230403191600.43487-3-fcagnin@quarkslab.com)).
  emu's `Vcpu` does not wrap them yet (gdb-stub.md "What simee has today").

Both therefore support the mechanism by design, and both write only debug registers, never guest
memory. Whether a given Apple or server arm64 host exposes enough breakpoint slots, and whether
HVF honors them for EL1 instruction fetches in a guest with its own stage-1 tables, is the part
only a run can answer.

## Constraints that shape the design

1. **Per vCPU, on every vCPU.** Debug registers are per core. A breakpoint on `do_exit` must be
   set on all vCPUs, and HVF's setters must run on each vCPU's own thread, so they go through the
   debugger mailbox at the gate (gdb-stub.md). QEMU's review found the same two bugs to avoid:
   traps must be on for every vCPU, and the breakpoint list must be VM-wide.
2. **Virtual addresses, so KASLR matters.** A breakpoint matches a VA. The address is
   `kallsyms` plus the slide VMI already derives (`Kallsyms::slid`, `kimage_voffset`). A
   trace set up before the slide is known is wrong, so tracing starts after phase 2 of VMI.
3. **A hit stops the instruction, so a hit costs two exits.** The exception fires before the
   instruction runs. To continue, emu must disable that slot, single-step one instruction
   (`MDSCR_EL1.SS` plus `PSTATE.SS`), then re-arm, with the other vCPUs free to run through the
   function in that window and miss events. Handling that window (hold the other vCPUs for the
   step, or accept the loss and count it) is the main design question the measurement must price.
4. **Few slots.** Hardware has a handful of breakpoint registers; `do_exit`, a binder entry and
   a binder reply use three. Tracing is a short list, not a general probe set.
5. **Interrupts during a step** land the step in a vector, so the step masks `PSTATE.I` and
   restores it (gdb-stub.md "Risks").
6. **Stage-1 only context.** Linking a breakpoint to `CONTEXTIDR_EL1` would scope it to one
   process, but only helps if the guest kernel sets `CONFIG_PID_IN_CONTEXTIDR` (unchecked).

## Visibility to the guest

Reasoned, not measured:

- **Guest memory**: untouched. No checksum of kernel text, `kprobes` or `/proc` listing differs.
- **Debug registers**: the guest's reads of `DBG*` and `MDSCR_EL1` trap and are answered from a
  shadow of the guest's own values (the HVF sysreg arm today answers RAZ/WI, which a debugger
  must replace with a shadow). The guest sees no difference unless it counts slots: while emu
  owns the registers, a guest `perf` hardware breakpoint or an in-guest `lldb-server` watchpoint
  gets no effect. The doc and `help` must say so.
- **Timing**: each hit stops the vCPU for host time. With the guest clock frozen across the hit
  (the `Gate` in `clock.rs`) the guest's clock does not move, but its own cycle counters, if it
  reads them, and cross-vCPU effects (a lock holder paused while others spin, RCU grace periods,
  soft-lockup watchdogs) can. `do_exit` is rare per second; a binder transaction is frequent, so a
  binder breakpoint may be visible as latency. This is what the measurement decides.
- **Not hidden**: a guest that wants to detect tracing can time a hot function. The existing rule
  in vm-introspection.md applies: pausing and breakpoints are detectable by timing, and the
  feature is an explicit opt-in.

## Alternatives

- **Diff the walks** (already designed): death is a pid missing between two walks, a crash is
  `crash_dump64` with a target pid. No guest cost, no events inside the interval. Likely enough
  for app-death records; a breakpoint only adds exact time and exit code.
- **Stage-2 execute-never** on the page holding the function: no debug registers, no slot limit,
  but every instruction fetched from that 4 KiB page faults, and Hypervisor.framework's
  `hv_vm_protect` changes a VM-wide mapping. Probably worse than debug registers for a hot page;
  unmeasured.
- **Guest-side tracepoints** (ftrace, eBPF over adb): writes guest state and needs a rooted or
  debuggable build. It is the stock path, not the native one.

## Recommendation

Do not build a separate tracing path. Build it as a client of the gdb stub's phase 2
(`Debuggee` hardware breakpoints, mailbox, single-step) in two steps, so the cost question is
answered before any API exists:

1. **Experiment, behind the stub's work (#2568):** an `--ignored` test or `emu` flag that sets one
   breakpoint on `do_exit` on all vCPUs of a booted API 35 or 36 guest, counts hits with the
   hit-then-step cycle, and runs on a Mac (HVF) and on an arm64 Linux host with `/dev/kvm`.
   Record the hit rate while an app is force-stopped in a loop, the host time per hit, the effect
   on a fixed guest workload's wall time, and the slot counts. Results go to docs/benchmarks.md
   under the quiet-host protocol, and the verdict here.
2. **Only if the cost is low enough**, a `vmi trace` console command (opt-in, off by default)
   emitting events into the perf store. If not, VMI keeps the diff-the-walks design and says so.

Dependencies: #2568 (HVF debug traps and registers), the KVM gate and mailbox (gdb-stub.md "KVM's
gaps"), and VMI phase 2 (kernel virtual reads, the slide).

## Not yet measured

- Breakpoint and watchpoint slot counts on Apple silicon under HVF and on arm64 KVM hosts.
- Whether HVF delivers a debug exit for a hardware breakpoint on an EL1 fetch in a guest.
- Host time per hit (exit, decode, disable, step, re-arm, resume), per backend.
- Hits per second of `do_exit` and binder transactions on an idle and a busy API 36 phone.
- Guest-visible effect: workload wall time, soft-lockup or RCU-stall messages, with and without
  the guest clock frozen across a hit.
- Events lost on other vCPUs during the step window, with and without holding them.
- Whether Android's GKI config sets `CONFIG_PID_IN_CONTEXTIDR`.

## Sources

- [KVM API, 4.87 `KVM_SET_GUEST_DEBUG`](https://docs.kernel.org/virt/kvm/api.html)
- [KVM arm64 HW-assisted guest debug patch](https://patches.linaro.org/project/linux-arm-kernel/patch/1434716630-18260-11-git-send-email-alex.bennee@linaro.org/)
- [Linux `arch/arm64/kvm/debug.c`](https://sbexr.rabexc.org/latest/sources/29/5fc3aeafce290a.html)
- [QEMU: hvf guest debugging handlers for Apple Silicon](https://patchew.org/QEMU/20230403191600.43487-1-fcagnin@quarkslab.com/20230403191600.43487-3-fcagnin@quarkslab.com)

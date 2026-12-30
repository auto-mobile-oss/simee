# arm64 Android without KVM

A plan; only the gate of native user code is built ([The stub](#the-stub), `crates/emu-arm64stub`, not used by `emu`
yet). It is the arm64 counterpart of [x86-translator.md](x86-translator.md); measurements are in
[research/arm64-translator.md](../research/arm64-translator.md).

## Hosts

An arm64 Linux host without `/dev/kvm`: GitHub's arm64 runners, non-metal Graviton, Azure Cobalt, Google Axion,
Hetzner's arm64 servers, and containers on them. The guest is an unmodified arm64 system image on emu's own arm64 board
(`crates/emu-vmm/src/layout.rs`), the one HVF and KVM use. No QEMU.

x86-64 hosts running arm64 guests are not planned. x86-64 images of API 30 and later translate ARM apps themselves, and
it would need a second code generator.

## Shape

1. **A whole-system CPU in emu:** decoder, interpreter, then a translator for hot code. It runs any exception level. It
   is the reference for everything after it, and it can test itself against a real CPU, since the host runs the same
   instructions.
2. **Native user code:** each guest address space gets a host process. Its threads run the guest's EL0 code directly. A
   seccomp filter turns `svc` into a signal, and page faults arrive as SIGSEGV; both go to the guest's kernel, which emu
   translates. The host process's mappings follow the guest's page tables, over one file that holds guest RAM.

Step 2 is what makes app code run at the host's speed. Step 1 is needed for the guest's kernel anyway, so nothing is
thrown away if step 2 fails its measurement.

## What the board needs from software

With KVM and HVF the hypervisor provides these; here emu does:

- a GICv3 (distributor, redistributors, `ICC_*` registers, SGIs),
- the generic timer (`CNTV_*`, its interrupt, guest time),
- PSCI and `wfi` (today inside `hv/hvf.rs`),
- system and ID registers, and the stage 1 page walk.

The hypervisor seam (`hv/`) is a module chosen at compile time. On arm64 Linux it has to choose at run time between KVM
and this CPU, as `hv/x86.rs` does.

## Known problems of native user code

| Problem | Intended answer |
|---|---|
| A host with 16 KiB or 64 KiB pages can't map 4 KiB guest pages | Run 16 KiB images there, or translate everything |
| Pointer authentication keys belong to the host process | Start a guest's forked process by forking the host's, which keeps the keys; `exec` needs new ones: open |
| The host kernel answers ID register reads, with the host's features | Offer the guest kernel no feature the host lacks, and accept that an app sees host features the guest hides |
| `cntvct_el0` is read without a trap | The guest's virtual time is the host's counter less an offset; pausing needs more: open |
| The host's vDSO, and code the guest runs that calls the host directly | The stub unmaps everything that isn't its own or the guest's, the vDSO included |
| Guest code must not make host system calls | The seccomp filter is a security boundary, and no address of an instruction makes a call safe ([The stub](#the-stub)) |

The last row matters most: a guest that reaches the host's kernel has escaped the emulator.

## The interpreter

`emu-a64cpu` holds a vCPU and `emu-a64interp` runs it, at EL0 and EL1. On the arm64 board `emu` calls them when
asked to ([On the board](#on-the-board)).

It runs the general instructions of Armv8.0, CRC32, LSE, LRCPC and LRCPC2, SB and PAN, floating point and Advanced
SIMD with FP16, AES, PMULL, SHA-1, SHA-2, SHA-3, SM3, SM4, RDM, DotProd, FHM, FCMA, JSCVT, FRINTTS, I8MM and BF16,
takes exceptions, `CPACR_EL1.FPEN`'s trap among them, and translates with `emu-a64walk`. The ID registers offer exactly
that. Of the words [research/arm64-coverage.md](../research/arm64-coverage.md) decoded in the API 36 image, what is
undefined on the CPU offered is HLT, LDRAA, LDRAB, LDLAR and STLLR. This counts forms, not which system registers the
MRS and MSR words name: that needs a boot.

Floating point is computed in integers (`float.rs`), after the Arm ARM's pseudocode, so it doesn't depend on the host.
`emu-a64diff` compares every vector operation, shape and size the decoder knows with an Apple CPU, from the same V
registers, `FPCR`, `FPSR`, flags and memory, and they match bit for bit. SM3 and SM4, which that CPU lacks, are tested
with their standards' examples. `FEAT_AFP`, `FEAT_EBF16` and trapped floating point exceptions aren't there.

Not built:

- breakpoints, watchpoints and software single step: the registers hold what is written and never fire, though Armv8
  requires them;
- asynchronous SError, and `ISR_EL1`, which `Env` has to answer;
- a `WFE` event register: `WFE` is only handed to the caller;
- a store-exclusive compares the bytes with what the load saw, so another vCPU's write of the same value goes unseen;
- barriers, acquire and release are the host's full fence.

## On the board

`EMU_ARM_CPU=interpreter` runs the arm64 machine on the interpreter instead of KVM or Hypervisor.framework
(`hv/arm.rs`; `hv/soft_arm.rs`), with `emu-gicv3`'s GIC and timers and PSCI shared with `hv/hvf.rs`. Without the
variable nothing changes. It is for hosts without a hypervisor; on a Mac it is a fast loop to debug in.

One vCPU: a machine that asks for more gets one. No floating point or Advanced SIMD yet, so Android's kernel reaches
`/init` and the first such instruction there stops the machine. No renderer, guest clock commands, profiler or
suspend to RAM.

`scripts/soft-arm-boot.sh <system-image-dir>` boots an image's kernel and ramdisk; `soft-arm-boot.yml` runs it on
`ubuntu-24.04-arm`. CPU 0 prints how many instructions it ran when it stops, and every 30 s.

## The stub

`crates/emu-arm64stub`, the gate of piece 8 (simee#6234).

### The threat

The guest is hostile. It runs natively, so it can run **every instruction in its process, the stub's `svc`s included**,
with any registers, and it can write any memory that process can write. So a filter that allows calls "from the stub's
address" protects nothing: the guest branches there. Nor does anything the stub's code checks first: the guest
branches past it. (An earlier version of this document said to allow by the stub's address only. That is wrong.)

The rule instead: **a system call a thread's filter allows must be harmless to the host whoever makes it, with
whatever arguments pass the filter.** Instruction addresses appear in the filter only to route calls: the guest's own
`futex` and `rt_sigreturn` must trap and reach the guest's kernel.

### The design

- **A process of its own.** The stub is a few pages of assembly written into a memory file and `exec`'d, so it starts
  with none of the supervisor's memory. It then unmaps everything outside its region (the stack the kernel made, the
  vDSO), and keeps two descriptors besides `/dev/null`: guest RAM and an `eventfd`. `RLIMIT_CORE` is 0.
- **Guest threads** (one for each vCPU, made at start) may make three calls: `rt_sigreturn`, and `futex` wake and wait
  on their vCPU's two mailbox words. Everything else traps, `clone`, `mmap`, `mprotect`, `write` and `exit` included.
  A guest that jumps to the stub's `svc`s gets a signal return (which changes only its own thread) or a `futex` call on
  its own mailbox.
- **The mapper**, one more thread, is the only one that may change mappings: `mmap` of the RAM descriptor, shared and
  fixed, `mprotect` and `munmap`, at most 2 MiB a time, never in the stub's region; `futex` wait on its request word;
  `write` to the `eventfd`. Anything else kills the process. Guest threads share its address space but can't steer it: it
  keeps its state in registers, reads only its code and a page mapped read only, and blocks every signal. So a guest
  process can't map pages of guest RAM the guest's kernel didn't give it, and can't forge "done": only the mapper can
  write the `eventfd`.
- **The signal handler** copies registers to the vCPU's mailbox and waits. Its memory is the guest's to corrupt, which
  gives the guest nothing: a hijacked handler has the same filter.
- **The supervisor** treats every mailbox as hostile: it copies values once, bounds them, waits with a limit, and must
  clear `pstate` to EL0's bits before the guest's kernel sees it (`regs::el0_pstate`), or a process could claim to have
  trapped from EL1.
- **Fail closed.** A guest that forges a signal frame to block `SIGSYS`, or to move the signal stack to a page that
  can't be written, is killed by the host's kernel at its next call; the call still doesn't run.
- **Interrupts.** The supervisor kicks a thread with `SIGUSR1`. A forged frame can block it; `ptrace` then clears the
  mask. Where `ptrace` isn't allowed, killing the stub is the only recourse.

The host's kernel is still reachable where any native program reaches it: exception entry, page faults, signal delivery,
the filter itself, and the two calls above. Each stub is a separate process, so speculation attacks between guest
processes are those between host processes.

### Alternative: `ptrace` only

`PTRACE_SYSEMU` stops a thread at each system call without running it, with no filter and no code in the stub, so there
is nothing for a guest to jump to. It is easier to argue and costs 13 to 15 µs a call across two CPUs
([research](../research/arm64-translator.md#the-stub)), so it isn't the design.

### Tests

`tests/escape.rs` runs every system call number from guest code and from every `svc` of the stub with hostile arguments,
and compares the host's view of the stub's mappings, descriptors and threads before and after; stores to the stub's code
and request page; loads from the supervisor's addresses; asks the mapper to map over the region; forges signal frames;
blocks the kick; and fills the mailbox with garbage. The filters' decisions are also tested on every host.

### Open

- **`fork`.** Not built. A forked stub keeps the pointer authentication keys (tested with a plain `fork`). The mapper
  can't do it: threads it created would inherit its filter, which kills where the guest's must trap. It needs one more
  register-only thread with its own filter, whose default is a trap, and a way to give the child its own mailboxes and
  `eventfd`. `exec` takes a new stub, and so new keys.
- **Scalable vector state (SVE).** The handler switches FPSIMD registers only. On a host with SVE, a frame with live SVE state restores
  from that, so switching guest threads on a host thread would lose vector registers. Must be fixed before guest
  threads are scheduled onto stub threads.
- **39-bit hosts.** The region sits at 2^40, above a 39-bit guest. A 39-bit host has no address above such a guest; a
  region at 0x20_0000_0000 runs a static program, but an Android guest may want it, and then that process has to be
  translated. Not tried on a 39-bit kernel.
- **Code the supervisor writes** into a page a guest runs needs cache maintenance.
- 16 KiB and 64 KiB host pages, as above.
- Several vCPU threads of the supervisor must take turns at one mapper.
- A guest can use all the host CPU and mappings (`vm.max_map_count`) its process is given; limits are the host's.

## Pieces, in order

Epic simee#6227; each piece is an issue under it (#6228 to #6235). Pure code a guest controls goes in dependency-free crates with proofs in `verify/`.

1. Stage 1 page walk (`emu-a64walk`, proved).
2. Decoder (`emu-a64dec`), measured against what an Android image holds
   ([research/arm64-coverage.md](../research/arm64-coverage.md)); what a boot executes is still to be counted.
3. Interpreter: integer, system, exceptions ([The interpreter](#the-interpreter)); then floating point and Advanced
   SIMD.
4. Comparison of the interpreter with the host CPU on random instructions.
5. GICv3 and the generic timer (register state proved where pure).
6. The arm64 Linux seam: choose KVM or this CPU at run time.
7. Boot: kernel to `/init`, then `sys.boot_completed`, on a hosted arm64 runner.
8. Native user code: stubs, filter, mappings.
9. Translator for the kernel's hot code.

## Targets

On `ubuntu-24.04-arm` without KVM, API 36:

1. The kernel reaches `/init` with the interpreter.
2. `sys.boot_completed=1`.
3. With native user code: a CPU benchmark inside the guest takes at most 1.3 times its time on the host, and Settings
   cold starts at least twice as fast as `qemu-system-aarch64` with TCG on the same runner (measured beside it as a
   baseline only).

Piece 8 starts with a gate: a static arm64 program running in a stub, its system calls answered by emu, with the signal
and mapping costs of the research document. If a trapped call costs much more there, or the filter can't be made tight,
we stop and translate everything.

The gate's result: the program runs and the filter holds its tests. With both sides spinning, a trapped call costs
1.4 µs and a fault 5.0 µs on the research document's CPU (Neoverse-V3), 1.5 and 1.6 times its figures; on a
Neoverse-N2, 1.9 and 6.9 µs ([research](../research/arm64-translator.md#the-stub)). The difference is the hand-over to
another process, which those figures left out. Whether that is close enough is not decided.

# arm64 Android without KVM

A plan, partly built: the interpreter boots the board ([On the board](#on-the-board)) and, opted into, runs guest user
code natively ([Native user code](#native-user-code)). A first translator is opted into as well
([The translator](#the-translator)). It is the arm64 counterpart of [x86-translator.md](x86-translator.md); measurements are in
[research/arm64-translator.md](../research/arm64-translator.md).

## Hosts

An arm64 Linux host without `/dev/kvm`: GitHub's arm64 runners, non-metal Graviton, Azure Cobalt, Google Axion,
Hetzner's arm64 servers, and containers on them. The guest is an unmodified arm64 system image on emu's own arm64 board
(`crates/emu-vmm/src/layout.rs`), the one HVF and KVM use. No QEMU.

The translator also runs on an Apple silicon Mac, where it is for working on: a Mac has Hypervisor.framework.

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
| Pointer authentication keys belong to the host process | Turn them off in every stub: the guest is offered no pointer authentication, so its signed returns are no-ops, in a forked process too ([Native user code](#native-user-code)) |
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
`emu-a64diff` compares the instructions EL0 may run with the host's CPU: general and vector ones by random words of
every operation, shape and size the decoder knows, with registers, `FPCR`, `FPSR`, flags and memory, and exclusives,
branches, PC-relative and system instructions in their own sequences, and loads and stores against pages that aren't
mapped or may only be read, across them, misaligned and from an SP base. Its cases and memory don't depend on the host's
CPU: anything that implements its `Executor` trait runs them, and the translator is compared with the interpreter that
way. A night's run is on a Linux arm64 runner and a
Mac (`a64-diff-nightly.yml`, [what it leaves out](../../crates/emu-a64diff/MAP.md)). SM3 and SM4, which Apple's CPUs
lack, are also tested with their standards' examples. `FEAT_AFP`, `FEAT_EBF16` and trapped floating point exceptions aren't there.

Not built:

- breakpoints, watchpoints and software single step: the registers hold what is written and never fire, though Armv8
  requires them;
- asynchronous SError, and `ISR_EL1`, which `Env` has to answer;
- a `WFE` event register: `WFE` is only handed to the caller;
- a store-exclusive compares the bytes with what the load saw, so another vCPU's writes that put the old value back go
  unseen ([Several vCPUs](#several-vcpus));
- barriers, acquire and release are the host's full fence; a store-release has one after it too, so that a later
  load-acquire stays after it.

## On the board

`EMU_ARM_CPU=interpreter` runs the arm64 machine on the interpreter instead of KVM or Hypervisor.framework
(`hv/arm.rs`; `hv/soft_arm.rs`), with `emu-gicv3`'s GIC and timers and PSCI shared with `hv/hvf.rs`. Without the
variable nothing changes. It is for hosts without a hypervisor; on a Mac it is a fast loop to debug in.

It runs the machine's vCPUs, at most 16, each on a host thread of its own ([Several vCPUs](#several-vcpus)). No guest
clock commands, profiler or suspend to RAM. Every 30 s each vCPU says how much it has run and which interrupts it took.

A graphics blob is memory the host mapped, not the hypervisor: the interpreter keeps its own map of it
(`hv/soft_arm.rs`), and Metal memory and the renderer's own pages are off. Android's timeouts are stretched 50 times
(`ro.hw_timeout_multiplier`, `emu_avd::slow_guest`): at 10, the system server's watchdog killed it during its first
boot. How fast it runs: [the research notes](../research/arm64-translator.md#the-interpreters-speed).

How far Android gets (API 36 `google_apis` with `emu -avd` on an M3 Max Mac, 2026-12-30, a `--profile dist` build,
about 31 million instructions a second beside other work): `sys.boot_completed=1` after 71 minutes, on the second boot
of its data partition, and the screen is drawn. On the first boot, with empty data, the system server started at 26
minutes, the package manager was ready at 77 and the activity manager at 117; then the watchdog, at 10 times its
timeouts, killed the system server. No first boot at 50 times has finished yet. System UI still got one "isn't
responding" report, and `adb` commands take from seconds to minutes.

On GitHub's `ubuntu-24.04-arm` the first boot reaches `sys.boot_completed` on 1, 2 and 4 vCPUs, interpreted and with
native user code, and 4 was the quickest of these (single runs; [benchmarks-pending.md](../benchmarks-pending.md)).

**Missed graphics pings.** The renderer's render thread says it is going to sleep and doesn't look at its ring
again, so a guest that wrote to the ring just before, having read that the thread was awake, sends no ping. The
guest's waiting thread is real-time: it spins, then sleeps a microsecond at a time, which is less than this CPU takes
to handle the timer's interrupt. On one vCPU nothing else in the guest then runs again (rcu and workqueue stall
reports, about 3,000 interrupts a second, all the virtual timer's). Hosted boots on one vCPU ended so about half an hour
in, with every render thread asleep. With more vCPUs the same spin takes one of them for as long as it lasts, and as
many spinners as vCPUs would be the same stop. So on this CPU the emulator pings every ring every 100 ms (`virtio/gpu.rs`,
`wake_rings`). The renderer's side is unchanged.

`scripts/soft-arm-android.sh <emu> <avd>` boots an AVD on it and keeps the guest's logcat (`scripts/soft-arm-phases.py` says when each
phase came); `soft-arm-boot.yml` runs both scripts on `ubuntu-24.04-arm`, and its
`boots` input runs any list of boots side by side, each with its own `EMU_ARM_TRIMS`.
`scripts/soft-arm-boot.sh <system-image-dir>` boots an image's kernel and ramdisk. CPU 0 prints how many instructions
it ran when it stops, and every 30 s.

## Boot trims

On this CPU a boot leaves out what nobody waits for (`emu_avd::soft_trim`, #6233). `EMU_ARM_TRIMS` is `default` (also when
unset), `none` (the image's own behavior), or trim names separated by commas. Only `EMU_ARM_CPU=interpreter` reads it; a guest on
KVM, Hypervisor.framework or any other CPU is told nothing, and so is `-unmodified-image` and an API 30 or older image (no
bootconfig). The start says which trims it used, and `-dry-run` lists them.

| Trim | Default | What it does | What a user loses |
|---|---|---|---|
| `boot-animation` | yes | bootconfig `androidboot.debug.sf.nobootanimation=1`, what `-no-boot-anim` sends | the boot animation, which a `-no-window` boot doesn't show anyway; the boot goes on as soon as the home screen is up |

No security feature is turned off by a trim. Turning off `dm-verity` or `/data`'s encryption would save more, and is not here:
that is a choice for the owner, and would be off by default. Where the rest of a boot's time goes, and the trims tried that
changed nothing (first-boot dexopt, zygote's graphics preload), is in
[the research notes](../research/arm64-translator.md#where-an-android-first-boots-time-goes-6233).

## Several vCPUs

Each vCPU has its own thread, registers, software TLB, timers, redistributor and CPU interface; the distributor, guest
RAM and the devices are shared (`hv/soft_arm/smp.rs`). PSCI `CPU_ON` and `CPU_OFF` turn a thread's vCPU on and off.
A change of the GIC that another vCPU must see (an SGI, a device's line, a write of the distributor) marks it and wakes
it from `wfi`, or signals its stub's thread. A `WFE` gives up the host CPU.

- **Invalidation.** A vCPU makes its own `TLBI` at once. The Inner Shareable forms, and `IC IALLU`, are also gathered,
  and at its next `DSB` it posts them to every other vCPU and waits until each has made them, between two of its
  instructions, or is parked in `wfi` or off, running nothing, and makes them before it runs again
  (`crates/emu-shootdown`, with a loom model). A vCPU that waits serves its own mailbox, so two that ask each other end.
  Past 32 operations a batch becomes one that drops everything (`emu-a64walk`'s `Batch`, proved); native stubs get the
  same operations as address ranges, which don't ([below](#native-user-code)). With
  translation on, `IC IVAU` goes the same way, as pages: the host's own instruction doesn't reach translated code.
- **Exclusives.** `STXR` is a compare-and-swap of the value `LDXR` read. It succeeds where hardware would fail only when
  others changed the value and put it back in between (ABA). That is sound for code that uses the pair as a
  compare-and-swap or a read-modify-write, which is what C, C++, Java and Rust atomics compile to: their operations
  promise no more. Code that relies on the monitor to see every write, as a hand-written lock-free list can, would
  break. None is known in Linux's arm64 code, but its sources aren't read here, so this is an assumption that a boot
  tests and nothing proves. The interpreter offers LSE, so a kernel that patches its atomics at boot uses `CAS` and
  `LDADD`, which have no such gap. Native user code runs its exclusives on the host's monitor.
- **Pairs.** 16-byte compare-and-swaps are the host's (`ldaxp`/`stlxp`, `cmpxchg16b`), one step against every other
  access.
- **Ordering.** Every guest barrier, acquire and release is the host's full fence, and an aligned access of up to 8 bytes
  is one host access, so what the guest orders is ordered on the host.
- **Instruction cache.** The interpreter reads each instruction from memory, so another vCPU's new code is seen at once.
  A native `IC IVAU` is broadcast by the host's CPUs themselves.

## Native user code

`EMU_ARM_NATIVE=1` beside `EMU_ARM_CPU=interpreter`, on an arm64 Linux host with 4 KiB pages and 48-bit addresses,
runs the guest's EL0 in stubs (`hv/soft_arm/native_el0.rs`). It is off by default until it is measured
([research](../research/arm64-translator.md#native-user-code-on-the-board)). Guest RAM is then a memory file.

- **Address spaces.** One stub for each vCPU and (`TTBR0_EL1`'s table, ASID), at most 256 over all vCPUs but 64 for
  each at least; the least lately run is ended. A stub is made and run on its vCPU's thread, as `ptrace` requires, so
  two threads of a guest process on two vCPUs run in two host processes over the same guest RAM.
- **Mappings** (`hv/soft_arm/mirror.rs`). A stub is a TLB of the guest's. A fault looks the page up in the guest's
  tables and maps it, with the 15 pages of its 64 KiB block that translate. What `emu-rammap::stub_page` accepts is
  all the guest can name: a page of guest RAM at an address outside the stub's region (proved in `verify/`).
- **Invalidation.** What a `TLBI` covers is looked up again in every stub that has it, before that stub next runs
  guest code; what the tables no longer have is taken away. No page table write is trapped: the architecture requires a
  `TLBI` to take a mapping away. The `TLBI`, and on the other vCPUs the shootdown their `DSB` waits for, only records
  the address range and ASID on each stub it concerns (`emu-a64walk`'s `stale`, proved): neighboring pages are one
  range, so a guest's page by page range flush stays one, a full set widens a range, and the kernel's half is left
  out. An address invalidation reaches other ASIDs' stubs only if they hold a global page. A stub that never runs
  again is never looked through; when a stub is made, those whose whole ASID was invalidated are brought up to date and
  the empty ones ended, so an exited process's stub does not linger. A local `TLBI VMALLE1`, with which Linux starts its ASIDs over, ends every stub.
- **Faults and calls.** A system call, a fault the tables explain and any other stop put the thread's registers back
  into the CPU, and the interpreter runs the instruction there: the guest's exception is the architecture's, with no
  second path that builds it.
- **Code.** A page is made coherent as it is mapped executable, and again at the guest kernel's `IC IVAU`.
- **Interrupts.** A device's line signals the running thread; a timer is waited out by the supervisor. A thread that
  blocked the signal has its mask cleared with `ptrace`; one that dies or still doesn't answer is ended, and its guest
  process is given an undefined instruction exception.
- **Memory no stub can have** (a device, a graphics blob, a page that isn't RAM) is interpreted: the fault's
  instruction and the 20,000 after it.
- **Time.** The guest's counter and `CNTFRQ_EL0` are the host's, which native code reads with no trap.
- **Vector registers** pass with the rest ([below](#vector-registers)). The guest is told of no SVE.

Native code sees the host's ID registers where the guest's kernel reads the interpreter's.

## The stub

`crates/emu-arm64stub`, piece 8 (simee#6234).

### The threat

The guest is hostile. It runs natively, so it can run **every instruction in its process, the stub's `svc`s included**,
with any registers, and it can write any memory that process can write. So a filter that allows calls "from the stub's
address" protects nothing: the guest branches there. Nor does anything the stub's code checks first: the guest
branches past it. (An earlier version of this document said to allow by the stub's address only. That is wrong.)

The rule instead: **a system call a thread's filter allows must be harmless to the host whoever makes it, with
whatever arguments pass the filter.** No filter
here routes a call by its instruction's address: a guest thread's traps them all.

### The design

- **A process of its own.** The stub is a few pages of assembly written into a memory file and `exec`'d, so it starts
  with none of the supervisor's memory. It takes guest RAM, an `eventfd` and its mailboxes as descriptors from a socket,
  unmaps everything outside its region (the stack the kernel made, the vDSO), and keeps three descriptors besides
  `/dev/null`: RAM, the `eventfd` and the socket. `RLIMIT_CORE` is 0.
- **Guest threads** (one for each vCPU, made at start) may make no system call: their filter traps every one. The
  supervisor traces them for as long as they live (`PTRACE_SEIZE`, `PTRACE_O_EXITKILL`).
- **The mapper**, one more thread, is the only one that changes guest mappings: `mmap` of the RAM descriptor, shared and
  fixed, `mprotect` and `munmap`, at most 2 MiB a time, never in the stub's region; `futex` wait on its request word;
  `write` to the `eventfd`. Anything else kills the process. Guest threads share its address space but can't steer it: it
  keeps its state in registers, reads only its code and a page mapped read only, and blocks every signal. So a guest
  process can't map pages of guest RAM the guest's kernel didn't give it, and can't forge "done": only the mapper can
  write the `eventfd`.
- **The forker**, the first thread, makes the copy of the process a guest's `fork` needs ([below](#fork)). It too runs on
  registers with every signal blocked. It installs its filter before it starts any thread, so every thread has it under
  its own; the host's kernel takes the strictest answer of a thread's filters. So the forker's holds the mapper's rules
  and traps the rest, the guest thread's still traps everything and the mapper's still kills.
- **A stop is the kernel's word.** There is no signal handler and no code of the stub's runs between a guest thread's
  stops. A system call, a fault or a kick stops the thread for its tracer; the supervisor learns of it from `waitpid`,
  `PTRACE_GETSIGINFO` and `PTRACE_GETREGSET`, and resumes it by writing its registers and `PTRACE_CONT`, delivering no
  signal. It reads no memory a guest thread can write.
- **The supervisor** treats the registers as hostile and clears `pstate` to EL0's bits before the guest's kernel sees
  it (`regs::el0_pstate`), or a process could claim to have trapped from EL1. A mailbox carries only what a thread says
  as it starts, before any guest code runs in its process.
- **The protocol is data** (`crates/emu-stubproto`): the start-up words, what a `waitpid` status says, the states a
  traced thread goes through, a stop's fields and which mappings are allowed. `verify/` proves it
  ([verification.md](../verification.md)); `stub.rs` makes the system calls and hands their answers to it.
- **Interrupts.** The supervisor kicks a thread with `SIGUSR1`, which stops a traced thread whatever it does.
- **`ptrace` is required**, of the supervisor's own children. Without it no stub starts. All of a stub's requests come
  from the thread that made it.

The host's kernel is still reachable where any native program reaches it: exception entry, page faults, signal delivery and
the filter itself. Each stub is a separate process, so speculation attacks between guest
processes are those between host processes.

### Fork

The supervisor sends the stub one message with three descriptors: a new channel (request page and mailboxes), a new
`eventfd` and a new socket. The forker `clone`s with `CLONE_PARENT`, so the new process is the supervisor's child, not
the stub's: it is waited for, kicked and killed like any stub, and outlives its parent. The copy sets
`PR_SET_PDEATHSIG` again, moves the new `eventfd` and socket to the old numbers, maps the new channel over the old one,
writes its process ID in its mailbox (before it has any thread that runs guest code, so the number can be trusted) and
starts vCPU threads and a mapper exactly as a new stub does. It keeps the pointer authentication keys and the guest
mappings; the pages behind them are guest RAM in both, so copying on write is the guest kernel's, with `protect` in each
stub. A guest thread of the parent may run meanwhile.

What the forker's filter adds, and why each is harmless in its hands (no guest thread can make it: its own filter is
still on it): `clone` with exactly the thread flags or `CLONE_PARENT | SIGCHLD` and no pointers; `recvmsg` on the socket
into one page; `dup3`, `close` and `mmap` of the three new descriptors to fixed places; `seccomp` with the two programs
on the request page; `rt_sigprocmask` to the empty set, `gettid`, `prctl(PR_SET_PDEATHSIG, SIGKILL)`, and
`write` of the failure word. The `recvmsg` message is in memory guest threads can write. The kernel reads it as the call
starts, and the forker writes it again each time; a guest that wins that race redirects or loses its own process's
descriptors, which it has no call to use.

### Vector registers

A guest thread keeps `V0` to `V31`, `FPSR` and `FPCR` (`Regs`), and a supervisor that moves guest threads between stub
threads carries them with the general registers. **SVE and SME are hidden from the guest**, and the stub enforces that
nothing of them passes between threads:

- The guest is told of neither (`regs::guest_hwcaps`, and the guest's ID registers when `emu` uses this).
- A host process can't be stopped from using them. So on a host with SVE the supervisor writes a thread's FP and SIMD
  registers at every resume, which clears the rest: upper vector bits, predicates and `FFR`.
- A thread that stops holding SVE state is reported (`Event::sve`): the guest ran an instruction it was told it doesn't
  have, and its kernel should end it as for an undefined one. This is seen at the thread's next fault or kick, not at
  the instruction, and not at a system call, where Linux's ABI discards those registers anyway.
- `FPMR` is written to zero at each resume where the host has it. **A host with SME gets no stub**: nothing ends
  streaming mode or `ZA` between guest threads yet.

Offering SVE would mean switching records of up to 8 KiB, and `ZA` many times that. Not built.

### The cost of a stop

A traced thread in a stop sleeps, so each resume wakes it on its CPU. The supervisor spins on `waitpid`, then yields,
then sleeps between looks; it has nothing to block on with a time limit. `PTRACE_SYSEMU` instead of the filter's trap
was not taken: at a system call stop arm64 uses `x7` for the direction and restores it over what the tracer wrote. The
measurements in [research](../research/arm64-translator.md#the-stub) are of the signal handler design; what tracing
costs beside it is in [research](../research/arm64-translator.md#a-trapped-call-before-and-after-tracing).

### Tests

`tests/escape.rs` runs, in a new stub and in a forked one, every system call number from guest code and from every `svc`
of the stub with hostile arguments, and the forker's calls with the arguments its filter allows,
and compares the host's view of the stub's mappings, descriptors and threads before and after; stores to the stub's code
and request page; loads from the supervisor's addresses; asks the mapper to map over the region; blocks the kick; writes the mailboxes while threads run and stop;
and fills the mailbox with garbage. The filters' decisions are also tested on every host.

### Open

- **SME.** A host with it gets no stub.
- **A fork the guest spoils** (it wins the race on the message) leaves a process that ends before it can say its ID, a
  zombie until the supervisor exits.
- **39-bit hosts.** The region sits at 2^40, above a 39-bit guest. A 39-bit host has no address above such a guest; a
  region at 0x20_0000_0000 runs a static program, but an Android guest may want it, and then that process has to be
  translated. Not tried on a 39-bit kernel.
- **Code the supervisor writes** into a page a guest runs needs cache maintenance.
- 16 KiB and 64 KiB host pages, as above.
- A guest can use all the host CPU and mappings (`vm.max_map_count`) its process is given; limits are the host's.

## The translator

`EMU_ARM_TRANSLATE=1` beside `EMU_ARM_CPU=interpreter`, on an arm64 Linux or macOS host (#6235). `emu-a64gen`
makes host code from a block of guest code and is pure; `emu-a64run` runs it, keeps the blocks and the TLB, and
hands everything else to the interpreter one instruction at a time. The interpreter stays the reference: a test
runs the same program from the same state on both and compares every register and every byte of RAM, and
`emu-a64diff`'s corpora run on it against the interpreter and the host's CPU (`tests/translator.rs`).

The guest and the host run the same instructions, which decides most of the design and sets it apart from the
x86-64 one:

| | arm64 on arm64 |
|---|---|
| Data processing | copied, with the register fields changed |
| Flags | the host's NZCV is the guest's; nothing written here sets flags |
| Barriers, acquire, release, LSE atomics | the host's own: one memory model, no extra fences |
| Code the guest writes | `IC` says so (the architecture demands it of the guest); no page of code is write protected or tracked |
| Faults | no host fault can happen, so there is no signal handler |

### Registers

The guest has 31 general registers and SP, the host as many. The translator takes X15, X16 and X17 as scratch and
the host's SP for the vCPU's area, and leaves X18, which macOS clears at will. That leaves 27 host registers:
guest X0 to X12 and X19 to X30 are in the same ones, the guest's SP is in X13 and its X18 in X14 (Android's kernel
keeps its shadow call stack pointer there). Guest X13 to X17 stay in the area: an instruction that names one loads
it into scratch and stores it back. The five are a first guess; counts from the guest's kernel should choose them
(`emu_a64gen::map`, one table).

Guest V0 to V31 are the host's V0 to V31, so a floating point or SIMD word is copied as it is; only one that
also names a general register (`FMOV`, `SCVTF`, `FCVTZS`, `DUP`, `INS`, `UMOV`, `SMOV`) has that field changed.

### Floating point and SIMD

The V registers are not loaded on the way into translated code: most runs of the kernel never touch them. The
first such instruction of a block checks one word of the area:

| It says | Then |
|---|---|
| `CPACR_EL1.FPEN` traps it here | the block leaves, and the interpreter raises the trap |
| allowed, not loaded | the gate's load routine: keeps the host's `d8` to `d15` and `FPCR`, loads the guest's V0 to V31, `FPCR` and `FPSR` |
| loaded | go on |

The way out stores V0 to V31 into the vCPU's registers and `FPSR` into the area, and gives the host its `FPCR` and
`d8` to `d15` back, whenever a block loaded them. So everything outside translated code (the interpreter,
exceptions, another way of running the vCPU) sees the registers in `CpuState` alone, and Rust's own vector code
can't disturb them. `CPACR_EL1` is read when a run of translated code starts, and only the interpreter writes it,
so no block or link has to be dropped when it changes. A host signal handled during translated code runs with
the guest's `FPCR`.

`FPCR` and `FPSR` are read and written in translated code. A write keeps the bits the CPU offered has; `FPCR` is
read back from the area, since a host without `FEAT_FP16` has no `FZ16`.

An instruction of an extension is copied only where the host has it (`Mode::host`); elsewhere the interpreter
runs it, as it does SM3 and SM4 on an Apple CPU. `FJCVTZS` is always the interpreter's: its Z flag for a flushed
denormal differs between CPUs.

Loads and stores of V registers go through the TLB like the others, `LD1` to `LD4` and `ST1` to `ST4` with the
instruction's own form from the translated address and its post-index made after it.

### Blocks

Up to 32 instructions, not past the end of a page, keyed by virtual address, physical page and mode (the view of
memory, whether accesses are translated, whether SP's alignment is checked, the host's features). A block ends at
a branch, or before the first instruction it doesn't translate.

| Way out | How |
|---|---|
| Direct branch in the same page | a `b` that first leaves for Rust, then is patched to the target block |
| Direct branch to another page, `BR`, `BLR`, `RET` | the jump cache of the view: 512 entries of guest and host address, in line |
| Anything else | back to Rust, with the guest's PC and a reason |

The block a lookup found for a PC, and the page a fetch went to, are remembered until a `TLBI` or a change of code, so
that leaving translated code for the interpreter doesn't walk the guest's tables again (65,536 lookups of 16 bytes, 1,024
fetches). They are kept for each set of translation registers (`TCR_EL1`, both `TTBR`s, `SCTLR_EL1`, `MAIR_EL1`) the CPU
has had, 511 sets at most: a guest that writes a `TTBR` at every kernel entry (KPTI) and again at every return finds
what it learned in each space when it comes back. So does each view's jump cache, which is looked at when code of the
view runs, against the registers it was filled under. The area's TLB isn't tagged and is emptied at each such write.
The block index is a hash table of seqlocked slots that is read without a lock (40 bytes a slot, sized for the cache).

A link within a page stays right whatever the mappings do: whoever runs the source runs that page. The jump cache
is emptied at every invalidation. Patching a `b` while another thread runs it is allowed (Arm ARM B2.2.5), so links
can be made in a shared cache. To come: cross-page links that compare a page number, as x86-64's do, and host
`BL` and `RET` for the guest's calls.

### Memory

A software TLB in line, direct-mapped, 256 entries for reads and as many for writes for each of three views: EL0's
rights (also `LDTR` and `STTR`), EL1's, and EL1's with PSTATE.PAN. An entry is a guest page's address and what added
to a guest address in it gives the host's.

```text
add/ldr  x15, <guest address>
ubfx     x16, x15, #12, #8
add      x16, x16, #table ; add x16, sp, x16, uxtx #4
ldp      x16, x17, [x16]           // the page, the difference
eor      x16, x16, x15             // below 4096 where the page matches
add      x16, x16, #size - 1
lsr      x16, x16, #12
cbnz     x16, miss                 // no flags used
add      x15, x15, x17
ldr      <register>, [x15]
```

One comparison finds a wrong page, an empty entry and an access that crosses pages (an empty slot holds a page of
another slot). Only RAM mapped as Normal memory gets an entry, so translated code reaches nothing else: devices, the
GPU's blobs, unaligned atomics and whatever faults are the interpreter's. A miss leaves, Rust fills the entry if the
access is allowed, and the interpreter runs the instruction. Every check comes before the instruction changes
anything, so the state the interpreter gets is exact.

The TLB is emptied by every `TLBI` and by a change of `TCR_EL1`, `TTBR0_EL1`, `TTBR1_EL1`, `SCTLR_EL1` or `MAIR_EL1`.
Flushing the TLB by ASID and address is to come. What a translator remembers of where addresses lead (its block
lookups, its fetches' pages, its jump caches) is emptied by a `TLBI` by ASID or of everything, and by a `TLBI` of one
address only for that page, or for its block when the tables have led a fetch to one of 2 MiB or 1 GiB: a count for
each page or block goes in the lookup's tag, and the entries of the fetch table and the jump caches are found and
dropped. A `TLBI` names bits 55:12 of the address (`emu_a64walk::tlb::operand`), so a kernel address, whose bits 63:56
are set, is compared by its low 44 page bits; what `flush_tlbi` is given, another vCPU's too, is the operations.

### Changing code

A guest that writes code must run `IC` before the new code runs, so only `IC` matters. `IC IVAU` of a page that has
blocks, and `IC IALLU` of any, make them unknown until their page is looked at again: the first block a lookup finds in a
page after that reads the page and compares its hash (a keyed 128-bit NH hash, a key for each run) with the one of the
bytes its blocks were made from. The same: the blocks stay and are linked as they were, since blocks are linked only
within a page; a different one: the page's blocks are dropped and made again. A block for a page with no blocks, or with blocks not known
to be of what it holds since an `IC`, is made, and the page's hash taken, from one read of the whole page, and a block made
from bytes of another hash drops the page's other blocks; for other pages the block's bytes are read as before. The jump
caches are emptied. Their code stays in the cache until its region is evicted. No write is watched. `CTR_EL0` must keep
`DIC` clear.

Between a store and the `DSB` that completes its `IC`, a vCPU may run the old instruction or the new, and here it can
run the new one and then the old: the interpreter reads RAM, a block made earlier doesn't. A guest, a test's included,
may rely on the new code only once the writer's `DSB` has returned and the runner has made an `ISB`.

### Interrupts

Each block takes its length from a budget and leaves when it isn't covered, so a run returns within its budget, to
the instruction. An instruction that unmasks interrupts while one waits leaves after it. Timers and devices are seen
between runs (4,096 instructions).

### vCPUs

Each vCPU has a code cache of its own by default, of 64 MiB (`EMU_ARM_CACHE_MB`, 16 to 120, clamped with a message: a
branch reaches 128 MiB), in regions of 4 MiB. Its index is sized for it (about 0.2 MiB of slots for each MiB of code) and
its memory is given as it is used. `EMU_ARM_CACHE=shared` makes the vCPUs share one cache (it boots no faster: see
`docs/research/arm64-speed/code-cache.md`, which also says what a shared cache would have to have before it is the
default). Each vCPU has its own `Translator`: area, software TLB, jump caches and lookups. With a shared cache a block
made by one is run by the others, and a link made by one is followed by all. `cache.rs` has the rules:

- **Regions and chunks.** The memory is regions of 4 MiB in a ring. A vCPU takes a chunk (256 KiB) of the region being
  filled and puts blocks in it with no lock; the books' lock (one `RwLock`) is taken to add a block to the index, to link,
  to take a chunk, and to drop a page's blocks. A block is generated for the word it will be at, so a chunk is the
  vCPU's until it is full.
- **Eviction.** When the region being filled is the last free one, the oldest goes: its blocks leave the index, and the
  branches in other regions that were linked into it are put back as they were made (they leave for Rust again, and are
  linked anew to another block). It is written again when no vCPU can still be in it. A vCPU that holds anything of the
  cache (an entry, a chunk) *pins* the eviction count it saw, and lets go before the interpreter runs; an eviction raises
  the count, and the region is free when every pin is gone or newer. A vCPU that has none to give (`no chunk`) runs the
  interpreter for an instruction and asks again, so nothing waits. A vCPU that sees a new count when it pins empties its
  jump cache and lookups.
- **New code.** A block is complete (stored, data cache cleaned, instruction cache invalidated) before the index has it.
  The Arm ARM (B2.2.5) wants an `ISB` on each thread that runs code another wrote, so a vCPU executes one before it
  enters translated code if a block was published since its last, and a link is made only to a block that every vCPU
  now in translated code has synchronized for (`Linked::Later`: it is made when the branch next leaves).
- **Changing code.** The call that hears of an `IC` for a page takes the page's blocks out of the index, counts `drops`,
  and empties its own jump cache; so does every other vCPU's when the board's mailbox reaches it. A block made from bytes
  read before a drop is refused when it is added. What a vCPU that has heard finds in the index is from the new bytes.
  Until the `DSB` of the `IC` completes a vCPU may run the old, as before.
- **Sleeping vCPUs** run nothing and hold no pin, so nothing waits for them.

A guest's `IC IALLU` changes what the index keeps, not the memory: see "Changing code".

### W^X

On macOS the cache is one `MAP_JIT` mapping: a thread writes it or runs it (`pthread_jit_write_protect_np`), and
`sys_icache_invalidate` publishes. A build with the hardened runtime would need
`com.apple.security.cs.allow-jit`. On Linux it is a memory file mapped twice, to write and to run, with
`DC CVAU`, `DSB`, `IC IVAU`, `DSB`, `ISB` over what was written.

### What is the interpreter's still

`FJCVTZS`, and the extensions the host lacks; exclusives (`LDXR`, `STXR`: a host monitor wouldn't outlive the TLB check); `CASP`;
`SVC`, `HVC`, `SMC`, `BRK`, `ERET`, `WFI`, `WFE`, `DSB`; every system register but `TPIDR_EL0`, `TPIDRRO_EL0`,
`TPIDR_EL1`, `SP_EL0`, `DAIF`, `NZCV` and `CurrentEL`; `TLBI`, `IC`, `DC` but `ZVA`; `MSR` to PSTATE but `DAIF`;
everything while stage 1 is off, and at EL1 on `SP_EL0`.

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
9. Translator for the kernel's hot code: [built in part](#the-translator). What a boot's kernel runs is in
   [research/arm64-boot-profile.md](../research/arm64-boot-profile.md). Next: the counts that order what is
   left (what still leaves translated code, and how often), proofs of the generator's arithmetic (TLB check, branch
   offsets) in `verify/`, links across pages.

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

The gate's result, of the design before stubs were traced: the program runs and the filter holds its tests. With both sides spinning, a trapped call costs
1.4 µs and a fault 5.0 µs on the research document's CPU (Neoverse-V3), 1.5 and 1.6 times its figures; on a
Neoverse-N2, 1.9 and 6.9 µs ([research](../research/arm64-translator.md#the-stub)). The difference is the hand-over to
another process, which those figures left out. Whether that is close enough is not decided.

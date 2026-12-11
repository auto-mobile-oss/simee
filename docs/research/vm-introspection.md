# Reading the guest kernel from the host: virtual machine introspection

emu owns its guest's RAM, so the host can read the Android kernel's own data structures straight
out of it: the task list, each task's CPU time, credentials, command line and memory counters.
Nothing runs in the guest and nothing goes over adb. This page records what that takes, what the
SDK's kernels make possible, a design that reuses the whole-system profiler's pieces, and a phased
plan. Written 2026-12-08. Nothing here has run against a booted guest yet; the only measurements
are scans of the kernel files in a local SDK, marked as such.

## Who it serves

- **Always-on per-app CPU and memory on Android** ([#666](https://github.com/auto-mobile-oss/simee/issues/666),
  [#678](https://github.com/auto-mobile-oss/simee/issues/678)). An iOS app is a host process, so #666 gets its
  CPU and footprint every second from the libproc pass simee already makes
  (`crates/sim-host/src/usage.rs`). An Android app lives in the guest, so #666's plan reads `/proc`
  over adb at 0.2 Hz, only while a reader holds a lease. #678 asks for the same series always on
  within 0.1% of one guest core. A host-side read of `task_struct` costs the guest no CPU at all,
  which no in-guest sampler can match.
- **Farm density.** Every adb poll is a process in the guest and a round trip on the host. Reads
  of guest RAM are host memory reads.
- **Cheaper observe and record.** The observe epic ([#2112](https://github.com/auto-mobile-oss/simee/issues/2112))
  and recording can ask "did the foreground process change?" from a host read (a task's
  `oom_score_adj`, its UID) instead of a guest query, and only then do the expensive read.
- **Instrumentation an app can't see.** Reads don't trap and don't change guest state. An app that
  checks for debuggers, `ptrace`, Frida or a modified `/proc` finds nothing. (Pausing the guest and
  breakpoints are detectable by timing; see "Safety and correctness".)
- **Crash and ANR signals without logcat.** A process that disappears between two reads, or the
  `crash_dump64` helper that debuggerd forks next to a crashing process, is visible in the task
  list.

## What already exists in simee

- **Guest RAM.** `emu_hvf::GuestRam` (`crates/emu-hvf/src/ram.rs`) is the guest's RAM, readable
  from any host thread through copying accessors. Its docs say a racing guest can only produce
  stale or torn values, never undefined behavior, and aligned `read_u64` is one atomic access. It
  builds on every unix host, so the same reader serves Hypervisor.framework and KVM
  (`crates/emu-hvf/MAP.md`).
- **The stage-1 walk.** `crates/emu-vmm/src/profile/mmu.rs` translates a guest virtual address to
  an IPA from TTBR0/TTBR1 and TCR: 4K, 16K and 64K granules, TBI, EPD, block descriptors, and
  `strip` for pointer-authentication codes. `PhysMem` is the trait it reads through, implemented
  for `GuestRam` and for test tables. This is the page walker VMI needs.
- **Register reads.** The profiler's rendezvous (`crates/emu-vmm/src/profile/hub.rs`) reads PC,
  x29, PSTATE, SCTLR, TCR and both TTBRs on each vCPU's own thread on Hypervisor.framework
  (`crates/emu-vmm/src/hv/hvf.rs`). KVM's `use_profiler` is a no-op today
  (`crates/emu-vmm/src/hv/kvm.rs`).
- **Kernel symbols.** `sim_core::profile::kallsyms` parses `/proc/kallsyms` and `System.map`
  (`crates/sim-core/MAP.md`), and `crates/sim-android/src/vm_profile.rs` reads kallsyms as root
  with `kptr_restrict` lowered for the one read. A user build (Play image) has no root, which
  docs/research/vm-profiler.md "What is left" lists as open.
- **The kernel image.** emu loads `kernel-ranchu` (raw or gzip arm64 `Image`) at
  `base + text_offset` in guest RAM (`crates/emu-vmm/src/boot.rs`), so the image's physical
  placement is known to emu. emu passes a random `kaslr-seed` in the device tree
  (`crates/emu-vmm/src/board.rs`, `crates/emu-vmm/src/machine.rs`), so the kernel's virtual
  base moves every boot ([#186](https://github.com/auto-mobile-oss/simee/issues/186) measured `_text` moving).
- **Pausing.** The guest clock's `Gate` (`crates/emu-vmm/src/clock.rs`) can hold every vCPU out of
  the guest, which a consistent snapshot could use.
- **Where results go.** The performance store (`crates/sim-core/src/perf/`,
  docs/research/perf-store.md) takes per-device series and records; `processes` on Android runs
  `ps -A` over adb (`crates/sim-api/src/android.rs`, `crates/sim-android/src/procs.rs`); app memory
  detail is `mem.rs`'s smaps and meminfo over adb (docs/research/android-memory-tools.md).

## What the SDK kernels ship (scanned 2026-12-08)

A script decompressed each `kernel-ranchu` in the local SDK, searched for a BTF header (magic
`0xeb9f`, version 1, a 24-byte header whose string section contains `task_struct` and `cred`),
read the embedded config (`IKCFG_ST`), the version string and the GNU build-id note. No guest was
booted. Every image is a raw arm64 `Image` (header magic `ARMd`), not an ELF.

| Image | Kernel | BTF in image | KALLSYMS_ALL | Pages, VA bits |
| --- | --- | --- | --- | --- |
| API 29 `google_apis` | 4.14.175 | no | yes | 4K, 39 |
| API 30 `google_apis`, `playstore` | (not read) | no (`DEBUG_INFO_BTF` not set) | yes | 4K, 39 |
| API 31 `google_apis` | 5.10.110-android12-9 | no | yes | 4K, 39 |
| API 33 `google_apis` | 5.15.119-android13-8 | yes, 3.36 MB types | yes | 4K, 39 |
| API 34 `google_apis`, `google-xr`, automotive | 6.1.23-android14-4 | yes | yes | 4K, 39 |
| API 35 `google_apis` | 6.6.30-android15-8 | yes | yes | 4K, 39 |
| API 36 `google_apis`, `playstore`, `ai-glasses` | 6.6.66-android15-8 | yes | yes | 4K, 39 |
| API 37 `google_apis`, Wear | 6.12.x-android16-6 | yes | yes | 4K, 39 |
| canary 2026-11-04 `ps16k` | 6.18.32-android17-5 | yes | yes | 16K, 47 |

Every image has `CONFIG_RANDOMIZE_BASE=y`, `CONFIG_IKCONFIG_PROC=y` and a GNU build id. API 33
and later set `CONFIG_DEBUG_INFO_BTF=y` and `CONFIG_DEBUG_INFO_BTF_MODULES=y`. API 34 and later set `CONFIG_RANDSTRUCT_NONE=y`, so `task_struct` is
laid out in source order. The API 36 image also sets `CONFIG_KASAN_HW_TAGS=y` and
`CONFIG_ARM64_MTE=y`: whether tags are live under emu's vCPUs is not yet checked, but a reader
must strip the top byte of kernel pointers either way (TBI1, which `mmu.rs` honors). It uses tick
CPU accounting (`CONFIG_TICK_CPU_ACCOUNTING=y`, `HZ=250`) with `CONFIG_SCHEDSTATS=y`.

So the image file carries everything a reader needs on API 33+: types (BTF), addresses (the
compressed kallsyms tables, which `CONFIG_KALLSYMS_ALL` extends to data symbols such as
`init_task`), the config, and a build id to cache by. API 29-31 carry kallsyms but no types.

## Prior art

- **[LibVMI](https://github.com/libvmi/libvmi)**: a C library for reading guest memory by
  physical or virtual address and by kernel symbol, on Xen, KVM and memory dumps. Linux guests
  need an offsets profile (`linux_tasks`, `linux_name`, `linux_pid`, `linux_pgd`), produced in
  the guest by a small kernel module or from a Volatility profile. Its `process-list` example
  walks `init_task.tasks` between a pause and a resume of the VM.
- **[DRAKVUF](https://github.com/tklengyel/drakvuf)**: agentless tracing on Xen built on LibVMI.
  It traces system calls by writing breakpoints into kernel code and hides them from guest reads
  with Xen's altp2m views ([Stealthy monitoring with Xen altp2m](https://xenproject.org/blog/stealthy-monitoring-with-xen-altp2m/)).
  The Xen project's own follow-up shows the shadow page can still be noticed
  ([Improving the stealthiness of VMI on Xen](https://xenproject.org/blog/improving-the-stealthiness-of-virtual-machine-introspection-on-xen/)).
- **[Volatility 3](https://github.com/volatilityfoundation/volatility3)**: memory forensics over
  dumps. Types and symbols come from an Intermediate Symbol File (ISF, JSON). Its Linux automagic
  finds the kernel by its banner, then derives the physical and virtual KASLR shifts from
  `init_task` ([automagic/linux.py](https://volatility3.readthedocs.io/en/latest/_modules/volatility3/framework/automagic/linux.html)).
  ISFs come from DWARF ([dwarf2json](https://github.com/volatilityfoundation/dwarf2json)) or, with
  no debug kernel, from BTF plus kallsyms ([btf2json](https://github.com/vobst/btf2json),
  [a walkthrough](https://www.iblue.team/memory-forensics-1/volatility-plugins/generate-custom-profile-using-btf2json)).
  btf2json's approach is the one this page proposes, done once per kernel build.
- **[vmlinux-to-elf](https://github.com/marin-m/vmlinux-to-elf)**: recovers the compressed kallsyms
  tables from a raw kernel image, including arm64 `Image`. Proof that addresses can come from the
  image file without root.
- **[The `vmi` crate](https://github.com/vmi-rs/vmi)**: a Rust VMI framework with Linux and
  Windows guest modules, Xen only and amd64 only per its docs. Worth reading for API shape; not a
  dependency (no arm64, no Hypervisor.framework).
- **[perf kvm](https://man7.org/linux/man-pages/man1/perf-kvm.1.html)**: host-side guest PC
  sampling with a copied kallsyms, the profiler's starting point (docs/research/vm-profiler.md).

## How the pieces of a Linux guest are found

**Types.** BTF ([kernel docs](https://docs.kernel.org/bpf/btf.html)) is a header, a type section
and a string section. A struct is `BTF_KIND_STRUCT` with members as (name, type, bit offset).
`task_struct.tasks`, `.pid`, `.tgid`, `.comm`, `.real_cred`, `.mm`, `.se.sum_exec_runtime`,
`.signal`, and `cred.uid`, `mm_struct.arg_start`, `.arg_end`, `.pgd`, `.rss_stat` are lookups by
name. In the image the BTF blob sits between `__start_BTF` and `__stop_BTF`; the magic scan above
found it, and the kallsyms pair gives its exact bounds.

**Addresses.** `kallsyms_offsets` (with `CONFIG_KALLSYMS_BASE_RELATIVE`, set on API 36),
`kallsyms_names`, `kallsyms_token_table` and `kallsyms_token_index` decode to every symbol's link
address ([kernel/kallsyms.c](https://github.com/torvalds/linux/blob/master/kernel/kallsyms.c)).
Locating the tables in a raw image is a pattern search, as vmlinux-to-elf does. A userdebug image
can also give `/proc/kallsyms` over adb (`vm_profile.rs`), which already carries the slide.

**Physical addresses without a vCPU.** On arm64 the KASLR seed moves the kernel's virtual base;
emu's direct boot puts the image at a physical address emu chose. So a symbol in the image is at
IPA `entry + (link address - link _text)`, `entry` from `boot.rs`'s `Loaded`. This needs on-device
confirmation that the kernel doesn't move itself physically when booted this way
([arm64 booting](https://docs.kernel.org/arch/arm64/booting.html)).

**Virtual addresses.** Pointers inside structures are virtual: kernel image addresses for statics,
linear-map addresses for slab objects. `swapper_pg_dir`'s IPA (from its symbol) is the kernel
half's root table, and TCR's T1SZ and TG1 follow from `CONFIG_ARM64_VA_BITS` and the page size in
the embedded config ([arm64 memory layout](https://docs.kernel.org/arch/arm64/memory.html)). That is
enough for `mmu.rs` to translate any kernel address with no register read at all. Reading
`kimage_voffset` gives the slide directly, as a cross-check. Where a vCPU's TCR and TTBR1 are
available (the profiler hub on HVF), they confirm the derived values.

**User memory.** A process's table root is `mm->pgd`, a linear-map address; translated, it is the
TTBR0 base for that process. `/proc/<pid>/cmdline` is `mm->arg_start..arg_end` read through it
([fs/proc/base.c](https://github.com/torvalds/linux/blob/master/fs/proc/base.c), `get_mm_cmdline`).
A page swapped to zram isn't readable; the reader falls back to `comm`.

**x86_64.** The same with a 4-level (or LA57 5-level) walk from CR3 or `init_top_pgt`. A
`bzImage` holds a compressed `vmlinux`, so BTF and kallsyms come after decompressing the payload,
and x86 KASLR also randomizes the physical base, which Volatility finds from `init_task`. No x86
image was scanned for this page; emu's x86 machine is `crates/emu-vmm/src/x86/` on WHPX.

### Android's process identity

- **UID.** `task->real_cred->uid`. An app's UID is `userId * 100000 + appId`, with app ids from
  10000 (`AID_APP_START`, `AID_USER_OFFSET` in
  [android_filesystem_config.h](https://cs.android.com/android/platform/superproject/main/+/main:system/core/libcutils/include/private/android_filesystem_config.h)).
- **Package.** Zygote renames a forked app with `prctl(PR_SET_NAME)` (`comm`, 15 characters, so
  truncated) and by rewriting its argument area, so `cmdline` holds the full process name
  (`com.example.app` or `com.example.app:remote`). UID to package for apps with no running process
  comes from `packages.list`, read over adb once per install, not per sample.
- **CPU.** `task->se.sum_exec_runtime` is nanoseconds on the CPU, updated at every tick and context
  switch. A process's total is its threads' sum plus `signal->sum_sched_runtime` for threads that
  have exited, which is how the kernel computes `/proc/<pid>/stat`.
- **Memory.** RSS is `mm->rss_stat`: an array of `atomic_long_t` before 6.2, `percpu_counter` from
  6.2 (read the central count, or add every CPU's share through `__per_cpu_offset`). PSS needs
  every mapped page's map count: a full table walk per process, left for later.

## Design

### Where the code goes

- `crates/sim-core/src/kernel/`, pure parsing with unit tests on every host: `btf.rs` (header,
  types, member offsets by path such as `task_struct.se.sum_exec_runtime`), `kallsyms_image.rs`
  (the compressed tables found in a raw image), `ikconfig.rs` (the embedded config), `image.rs`
  (arm64 `Image` header, GNU build id, version string), and `layout.rs`: the handful of offsets and
  addresses the readers need, serializable as JSON.
- `crates/emu-vmm/src/vmi/`, beside `profile/` and built and tested on Linux like it:
  `kva.rs` (kernel virtual reads through `profile::mmu` from `swapper_pg_dir`), `tasks.rs` (the
  task-list walk), later `mm.rs`, `files.rs`. They read through `PhysMem` only, so the same code runs
  against `GuestRam` and against a fixture.
- No `unsafe`: `GuestRam`'s accessors are safe, and nothing here is a new FFI boundary (AGENTS.md).
- Both crates' `MAP.md` files get a line per module.

### Symbol discovery and the cache

At boot emu already has the kernel file. Once per kernel build it derives a `Layout` (BTF offsets,
kallsyms addresses, VA bits, granule, TBI) and caches it as JSON keyed by the GNU build id, in a
host cache directory shared across AVDs (several images in the table above share one kernel). The
AVD directory is untouched, per AGENTS.md. The order of sources:

1. BTF and kallsyms from the image (API 33+). No adb, no root, works on Play images.
2. For API 29-31: kallsyms from the image, and offsets from a small table per known build id,
   generated once from a booted userdebug guest by matching known values (a task's pid, comm and
   UID read over adb against the candidates in memory, as LibVMI's offset finder does inside the
   guest). Without an entry, VMI answers `Unsupported` and the stock path serves.
3. A `layout` mismatch at run time (the walk's validation fails, below) disables VMI for that boot
   and says why.

### The first reader: tasks and CPU

`vmi::tasks::walk(mem, layout) -> Vec<Task>` starts at `init_task.tasks`, follows `next` pointers
through the kernel half, and for each thread group leader reads pid, tgid, comm, UID,
`sum_exec_runtime` (own plus threads' plus `signal->sum_sched_runtime`), `oom_score_adj`, and,
for app UIDs, the `cmdline`. Per-thread rows are an option. CPU percent is the delta between two
walks over host time, which `sim_core::clock` can put on the guest's clock.

### How it is exposed

Front ends reach Android devices through the console and the display socket, and `sim-android`
never links the VMM (AGENTS.md). So:

- **emu console**: `vmi tasks [threads]` answers one compact line per task, like `profile status`
  (`apps/emu/src/console.rs`). `vmi status` says which layout source is in use or why VMI is off.
- **sim-api**: `processes` gains `backend: native`, with `auto` preferring it, the stock path
  being `ps -A` over adb. That fits the two-backend rule: one method, the result naming the path,
  and a test that runs both and compares pids, names and UIDs.
- **Perf store**: the device sampler writes per-app `cpu.pct` and `mem.rss` from VMI each second,
  always on, which is #666's Android per-app row and #678's done-when. `dumpsys meminfo` stays
  on demand for PSS and Java heap.
- **Events**: a pid gone between two walks is an app-death record in the store (#666's design);
  `crash_dump64` appearing with a target pid marks it a crash.

## Safety and correctness

- **Read-only, always.** The reader holds `PhysMem`, which has no write method. It never writes
  guest memory, including for breakpoints. Tracing, if it comes, uses hardware debug registers,
  which leave guest memory untouched, behind an explicit opt-in.
- **Torn and stale reads.** vCPUs keep running during a walk. The task list is RCU-protected in the
  guest ([What is RCU](https://docs.kernel.org/RCU/whatisRCU.html)), so a reader that doesn't hold
  the RCU read lock can follow a pointer to a task that was just freed and reused. Guest RAM is
  always mapped, so the worst case is a wrong value, never a host fault (`GuestRam`'s contract). The
  walk validates instead of trusting: `next->prev == cur`, a cap on the number of tasks, a seen-set
  for cycles, pid and tgid in range, `comm` printable, pointers inside the linear map or image.
  A failed check retries once, then reports a partial list as partial.
- **Pause when it must be exact.** A snapshot mode holds every vCPU at the clock's `Gate`
  (`crates/emu-vmm/src/clock.rs`) for the walk. It costs the guest a stall and is visible to it by
  timing, so it is for tests and fixture capture, not the always-on sampler.
- **Kernel version drift.** Offsets come from each image's own BTF, so a new kernel needs no new
  table. Semantics still drift (`task->state` became `__state` in 5.14; `rss_stat` became percpu in
  6.2), so readers check member names and kinds in BTF and refuse a shape they don't know, with a
  message naming the member. The fixtures cover every BTF kernel in the table.
- **Detectability.** Plain reads are invisible to the guest. Pausing and breakpoints are not; the
  doc and `help` say so.
- **Privacy.** Guest RAM holds app data. Reads are confined to the structures named here, and
  fixtures keep only the pages a walk touched.

## Testing without a device

- **BTF parser**: a small BTF writer in `sim_core::kernel::testing` (as `art_trace` has a
  `testing::Writer`) builds blobs with nested structs, anonymous unions, typedefs and bitfields;
  tests check member offsets by path and errors for cut or corrupt blobs.
- **Real kernels, when present**: an `--ignored` test runs the image readers over every
  `kernel-ranchu` under `$ANDROID_HOME` and checks the build id, the BTF bounds, `init_task` and
  `swapper_pg_dir` found, and the layout's offsets. Kernel files are not committed.
- **Page walker**: `mmu.rs` already has synthetic tables (`profile::mmu`'s test `Tables`); add a
  kernel half laid out as the config says, with tagged pointers.
- **Fixture dumps**: a recording `PhysMem` wraps `GuestRam` during one paused walk on a device and
  writes only the pages read, plus the layout, as a compressed fixture. Replays run `tasks::walk`
  on any host and compare with `ps -A` output captured at the same moment. A fixture's size is not
  yet measured.
- **Two-backend test**: `processes` native against stock on a fake adb plus a fixture.

## Performance

Not yet measured: the time for one task walk on an idle API 36 phone, its growth with the task
count, the per-second cost of the always-on sampler per device and across a 16-device farm, the
effect on `settle` time, and the paused mode's stall. Each goes in docs/benchmarks.md under the
quiet-host protocol when measured (#678's budget: under 0.1% of one guest core, and VMI's guest
cost should be zero since no guest code runs). The host-side cost is memory reads plus a few table
walks per task; `mmu.rs`'s walk already runs per sample in the profiler at 1 kHz on four vCPUs
(docs/research/vm-profiler.md).

## iOS

An iOS simulator app is a host process, a child of `launchd_sim`, so the host's own APIs are its
introspection: per-process CPU, footprint and energy from libproc (`crates/sim-host/src/usage.rs`),
the process tree, sockets, traffic, containers and crash reports from `crates/sim-debug`
(`crates/sim-debug/MAP.md`). There is no guest kernel to read, and nothing to build: VMI is how
Android reaches what iOS already has. The API stays the same on both: `processes`, `devices_usage`
and the per-app perf series name the same fields, with `backend` saying which path ran.

## Phased plan

1. **Image readers** (pure; landed in `sim_core::kernel`, #2576, tested on synthetic images, and `sdk_kernels_read` (ignored; `SIMEE_KERNEL_DIR` points it at a directory of kernels) reads real ones: read on 2026-12-08 from the SDK's API 29, 31, 33, 35, 36 and 37.0 arm64 `google_apis` images, 68K to 155K symbols each in 0.2-0.5 s; API 29's 4.14 kernel has `kallsyms_relative_base` zero in the file (the loader fills it in), no `swapper_pg_dir` symbol and no BTF; 6.12 still emits `kallsyms_relative_base`): BTF, kallsyms tables, config and build id from `kernel-ranchu`, the
   layout cache. Unit tests plus the ignored SDK test. Also gives #186 kernel symbols on Play images.
2. **Kernel reads with no vCPU**: `swapper_pg_dir` and the derived TCR through `mmu.rs`, checked
   against `kimage_voffset` and, on HVF, against a vCPU's registers.
3. **Tasks and CPU**: the walk, the console command, `processes {backend: native}`, fixtures.
4. **Into the store**: per-app CPU and RSS always on, death and crash records; the bench row.
5. **Later, each its own research**: per-UID network bytes from netd's BPF maps in kernel memory
   (the same maps `traffic` reads), open files and sockets from `files_struct`, PSS, x86_64 guests,
   and hardware-breakpoint tracing (HVF's debug-exception traps, KVM's `KVM_SET_GUEST_DEBUG`).

## Proposed issues

- **`vmi: read BTF, kallsyms and config from kernel-ranchu, cached by GNU build id`**. Pure parsers
  in `sim_core::kernel` for the BTF blob, the compressed kallsyms tables, the embedded config and
  the arm64 `Image` header, and a JSON layout cached per build id. Tested with a BTF writer and an
  ignored test over the local SDK's kernels. Also unblocks kernel symbols for #186 on user builds.
- **`vmi: kernel virtual reads with no vCPU, from swapper_pg_dir and the image's load address`**.
  Translate kernel addresses through `profile::mmu` with the root from `swapper_pg_dir`'s IPA and
  TCR derived from the config; cross-check with `kimage_voffset` and, on HVF, the profiler hub's
  registers. Confirm on a device that direct boot doesn't move the kernel physically. Depends on the
  first issue and #186's `mmu.rs`.
- **`vmi: the task list with per-process CPU time, UID and package name`**. Walk `init_task.tasks`
  with validation (back pointers, caps, cycles), read `sum_exec_runtime`, `real_cred->uid`,
  `oom_score_adj` and app `cmdline` through each process's tables. Fixture dumps captured with a
  recording `PhysMem` during one paused walk. Depends on the second issue.
- **`emu: a vmi console command and processes {backend: native}`**. `vmi tasks` and `vmi status` on
  emu's console, `sim-android` parsing them, and `processes` gaining the native backend with `auto`
  preferring it and a test comparing it with `ps -A`. Depends on the third issue.
- **`api: always-on Android per-app cpu.pct and mem.rss from vmi`**. Feed the device sampler's
  per-app rows from VMI each second with no lease and no adb, write app-death and crash records,
  and publish the overhead row under the quiet-host protocol. Depends on the fourth issue, #664 and
  #666; closes #678's always-on requirement if the budget holds.
- **`vmi: RSS for pre-6.2 and percpu rss_stat kernels, and API 29-31 offset tables`**. Read
  `mm->rss_stat` in both shapes through BTF, and build offset tables for the no-BTF images by
  matching known values from a userdebug guest. Depends on the third issue.
- **`vmi: x86_64 guests: CR3 walk, bzImage payload and physical KASLR`**. A 4-level and LA57 walker
  beside `mmu.rs`, BTF and kallsyms from the decompressed `vmlinux`, and the physical base found from
  `init_task`. Depends on the first three issues and the x86 machine
  (`crates/emu-vmm/src/x86/`).
- **`emu: hardware breakpoints for vmi tracing on HVF and KVM (research)`**. Whether debug-register
  breakpoints on kernel functions (`do_exit`, binder transactions) can be taken without writing guest
  memory on Hypervisor.framework and KVM, their per-hit cost, and how visible they are to the guest.
  Depends on the third issue and #186. Researched in `docs/research/vmi-hw-breakpoints.md`
  (#2583): feasible by design on both, costs unmeasured.

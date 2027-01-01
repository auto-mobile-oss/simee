# What an arm64 boot without KVM runs in the kernel

A sampled Android boot on simee's own arm64 CPU (`EMU_ARM_CPU=interpreter`, `EMU_ARM_NATIVE=1`; simee#6233,
simee#6235), taken 2026-12-31. It isn't a benchmark: a shared hosted runner, no quiet gate, one boot for each vCPU
count.

## Answer

- **The kernel work is broad.** No function holds more than 2.4% of the instructions (1 vCPU). 6,059 addresses hold
  half of the kernel's samples, 37,611 hold 90% and 90,888 hold 99%. No hand-written replacement of one routine pays; a
  general translator does.
- **System calls are most of it.** 55% of the instructions are the kernel working for a system call (`ioctl`, mostly
  binder, is 20%), 15% interrupts, 15% kernel threads, 7% programs' page faults.
- **The translator ([#6391](../design/arm64-translator.md#the-translator)) would take all but 4% of the kernel's
  instructions** (3% with 4 vCPUs). What it leaves is nearly all floating point, SIMD and crypto, and most of that is
  AES.
- **4% of the interpreted instructions are not the kernel**: they are user code, interpreted for up to 20,000
  instructions after a fault on memory no stub can map.
- **With 4 vCPUs, keeping the stubs' mappings right is a large host cost**: 138 s of vCPU 0's 1,010 busy seconds.

## Method

| | 1 vCPU | 4 vCPUs |
|---|---|---|
| Run | [52984201509](https://github.com/auto-mobile-oss/simee/actions/runs/52984201509), `android (1, 1)` | the same, `android (1, 4)` |
| `boot completed` | 3,892 s | 1,523 s |
| Samples up to then | 1,781,196 | 326,956 (vCPU 0 only) |

Both on `ubuntu-24.04-arm` (Neoverse-V3, 4 vCPUs, no `/dev/kvm`), API 36 `default` arm64 image, `--profile dist`,
`-no-window -no-snapshot -verbose -show-kernel`, the branch at `d2dec87a0`. That build is **before the faster
interpreter (#6393) and the translator (#6391)**. It is also from before this CPU's boots left out the boot animation
([boot trims](../design/arm64-translator.md#boot-trims), #6417), so the last phase below, 74.5% of the instructions, ran
with the animation playing; `"trims":"none"` keeps it.

About one interpreted instruction in 32,768 was recorded, at random distances: its word, its exception level, the
kernel's frame-pointer chain and the host time its step took (`hv/soft_arm/sample.rs`). The names are the booted
guest's own `/proc/kallsyms` and module list, read after the boot.

**How far to trust the numbers.** Shares below are of instructions. The times of single steps average 30% more than
the loop's own rate (83 ns against 63 ns), so compare them with each other only. For rare, expensive instructions
they are no use at all: one `TLBI` step of 0.75 ms, probably a preempted thread, scaled up to 2.5% of a boot's time.
"Activity" groups functions by their names, so it is a rough cut; "context" and the function tables are not.

### The sampler

It is off by default: `emu` samples only when `EMU_ARM_SAMPLE` names a file, only on the software arm64 CPU, and
not under `EMU_ARM_TRANSLATE`. It writes a text file for each vCPU (the named file, then `.1`, `.2`, ...), replacing
what is there, and adds to it every 30 s. Each line is one stack of what ran: a count, host nanoseconds, exception
level, kind and word of the instruction, and guest code addresses. The file holds no guest data beyond those
instruction words and addresses. `EMU_ARM_SAMPLE_EVERY` sets the mean distance between samples (16384 instructions).

## Where the instructions go

By what the kernel was doing (shares of all interpreted instructions):

| Context | 1 vCPU | 4 vCPUs |
|---|---|---|
| A system call | 54.5% | 39.3% |
| An interrupt and its softirqs | 14.8% | 23.5% |
| A kernel thread | 14.7% | 16.3% |
| A program's page fault | 6.6% | 7.7% |
| Boot code, or a chain cut short | 5.5% | 8.4% |
| User code (EL0) | 3.9% | 2.8% |

System calls, 1 vCPU: `ioctl` 19.7% (`binder_ioctl` 13.9%), `read` 5.3%, `write` 4.2%, `futex` 3.9%, `mmap` 2.4%,
`pread64` 2.2%, `bpf` 1.8%, `epoll_pwait` 1.8%, `openat` 1.8%. The timer interrupt (`arch_timer_handler_virt` and
what it calls) is 7.5%.

By activity:

| Activity | 1 vCPU | 4 vCPUs |
|---|---|---|
| Scheduler and idle | 24.5% | 22.8% |
| Memory allocation and reclaim | 11.0% | 12.7% |
| Filesystems | 8.9% | 8.1% |
| Locking and RCU | 7.0% | 6.9% |
| System call entry and return | 6.3% | 4.4% |
| BPF, SELinux, audit and seccomp | 5.4% | 4.9% |
| Disk and block (with disk encryption) | 5.2% | 6.0% |
| `mmap`, fork, exec and exit | 4.4% | 4.6% |
| Timers and clock | 3.9% | 4.4% |
| Binder (its own functions) | 3.7% | 1.8% |
| `memcpy` and user copies | 3.0% | 2.7% |
| Interrupts and softirq | 2.9% | 6.9% |

By module: `vmlinux` 94.6%, user code 3.9%, the BPF programs' compiled code 0.7%, `virtio_gpu` 0.3%, `virtio_mmio` and
`virtio_blk` 0.1% together.

The top functions (1 vCPU): `___update_load_sum` 2.4%, `aes_encrypt_block4x` 2.2%, `__schedule` 1.6%,
`update_load_avg` 1.1%, `__arch_copy_to_user` 1.0%, `update_curr` 1.0%, `binder_debug` 1.0%, `el0t_64_sync` 0.9%.

### By phase (1 vCPU)

The phases start where init starts the service.

| Phase | Guest time | Share | Most of it |
|---|---|---|---|
| Kernel and init | 0 to 764 s | 19.9% | disk and block 21% (`aes_encrypt_block4x` alone 9.8%), filesystems 15%, memory 13% |
| From zygote | 764 to 867 s | 3.3% | `mmap`, fork and exec 19%, memory 17%, scheduler 12% |
| From surfaceflinger | 867 to 946 s | 2.4% | `mmap`, fork and exec 18%, memory 18%, scheduler 15% |
| From the boot animation | 946 to 3,892 s | 74.5% | scheduler 29%, memory 10%, user code 5.2% |

## Instruction classes, and what the interpreter's time is

1 vCPU. Nanoseconds are a sampled step's, for comparison between rows.

| Class | Instructions | ns a step |
|---|---|---|
| Integer data processing | 36.0% | 69 |
| Load / load pair | 15.7% / 5.0% | 101 / 110 |
| Store / store pair | 7.0% / 5.4% | 97 / 111 |
| Branch / indirect branch | 14.8% / 2.7% | 66 / 60 |
| Floating point, SIMD, crypto | 3.6% | 116 |
| System register (`MRS`, `MSR`) | 2.5% | 68 |
| Hint | 2.2% | 54 |
| Atomic or ordered | 0.5% | 127 |
| Barrier | 0.3% | 62 |
| Cache, `TLBI`, `AT` | 0.24% | 298 |
| User code, all classes | 3.9% | 87 |

Up to `boot completed` the 1 vCPU boot ran 57.9 billion instructions in the interpreter in about 3,660 s: 63 ns each.
The same code on the host's CPU would take well under 1 ns an instruction (not measured here), so for the classes that
are nearly all of the boot, **nearly all of that time is the interpreter's overhead**, not the guest's work: fetch and
decode, a software translation for each access, and the registers in memory. The work that is real emulation whatever
runs the code (`TLBI`, the stubs' mappings, devices, `WFI`) is visible in emu's own counters instead:

| vCPU 0 up to `boot completed` | 1 vCPU | 4 vCPUs |
|---|---|---|
| Busy | 3,870 s | 1,010 s |
| Native user code, with mapping its pages | 179 s | 131 s |
| Reading stubs' mappings again after invalidations | 31 s (0.8%) | 138 s (14%) |
| Invalidations of everything | 241 of 1.9 million | 7,408 of 1.0 million |
| Waits for other vCPUs at `DSB` (overlaps the row above) | none | 56 s |

## What to do, in order

Sizes are of this profile, and for it none of the changes was built or timed. Since it was taken, #6441 booted Android
with the translator on ([its results](arm64-translator.md#a-boot-with-the-translator-6235)): with both of its fixes,
`boot completed` came about 2 to 3 times sooner than interpreted, on shared runners, and translation stays opt-in. So
the first half of 1 is done. That run counted floating point and SIMD as four of five instructions still interpreted,
which agreed with 2, and #6449 then translated them
([its results](arm64-translator.md#floating-point-and-simd-translated-6235)): translated boots of 4 vCPUs came 19% to
41% sooner than before it. So 2 is done as well.

| | Change | Size | Confidence |
|---|---|---|---|
| 1 | Boot with the translator on (done, #6441), then turn it on by default if it holds | Takes 96% of the kernel's instructions. The 4% left, at today's cost, caps the gain on kernel code near 14 times | Coverage: high. Speed: measured by #6441, not here |
| 2 | Translate SIMD and crypto, AES first (done, #6449) | 3.6% of all instructions, nearly all of what the translator leaves: about 4.6 ns for every guest instruction while it is interpreted, likely more than the translated code itself | Share: high. Gain: medium |
| 3 | 4 vCPUs: look stubs' mappings up only before they run, by ASID and address range (done, #6429) | Was up to 14% of a busy vCPU | Measured: [its results](arm64-translator.md#invalidations-with-native-user-code-on-several-vcpus-6429) |
| 4 | Return to native user code sooner after a fault on memory no stub maps | Up to 3.9% of interpreted instructions (2.8% with 4 vCPUs) | Size: high. Fix: medium, since each return to native code costs a resume |
| 5 | Guest settings: the logging, tracing and accounting nobody reads during a boot | 1 to 2% each at most | Low: no setting was tried |

About 3: `Batch` holds 32 operations (`emu_a64walk::tlb::BATCH`) and then becomes `Tlbi::All`, and the native mirror
answers that by walking every mapped page of every stub. With 1 vCPU there are no broadcasts to batch, and "everything"
is 30 times rarer.

About 5: seen in the samples are `binder_debug` (1.0%), the compiled BPF tracepoint programs (0.7%),
`psi_group_change` (0.8%), and in the kernel-and-init phase `format_decode`, `vsnprintf` and `bpf_verifier_vlog`
(about 3% of that phase). Whether a command line or a property stops any of them was not checked, and Android's low
memory killer needs PSI. Disk encryption's AES is 13% of the kernel-and-init phase; 2 makes it cheap without changing
the guest.

**What a translator must make fast**, by share: loads and stores (33%, so the software TLB's hit path), integer code
(36%), direct branches (15%), indirect branches (2.7%), then `MRS` of `SP_EL0` and `TPIDR_EL1` (the current task and
CPU, in every lock and RCU read). Its hot code is wide: 37,600 sampled addresses for 90%. Whether its 256-entry TLBs
hold that was not measured.

**Not worth moving to the host** on this evidence: the virtio drivers are under 1% together, and page zeroing and
copying with `memcpy` are about 5% spread over many callers.

A slower guest clock would cut the timer's 7.5% by the same factor, but native user code reads the host's counter
directly, so it isn't a small change.

## A first run that gave no names

Run [52965852958](https://github.com/auto-mobile-oss/simee/actions/runs/52965852958) (1 vCPU) took its samples, but
its `kallsyms` came back empty: simee's check for root runs `adb shell id -u` with a 10 s limit, which this CPU
doesn't meet. The kernel's addresses are random in each boot, so those samples can't be named. The script now runs
`su` itself. That boot also took 6,467 s, with `zygote` killed by signal 9 at guest times 3,345 s and 4,742 s; the
console log doesn't say why. Neither later boot did that.

## Not measured

- Here: a boot with `EMU_ARM_TRANSLATE=1` (the sampler is off under it), and anything built since #6393.
- vCPUs 1 to 3: the workflow uploaded only vCPU 0's samples. It uploads all of them now.
- Native user code's own instructions, and a boot with `EMU_ARM_NATIVE=0`.
- How long translation, TLB misses and leaving translated code would take on this code.
- What the sampler costs when it is off (it adds one compare an instruction) or on.
- Repeats: one boot for each vCPU count.

## Reproduce

```bash
gh workflow run soft-arm-boot.yml -f sample=true -f boots='[{"name":"cores-1","native":"1","cores":"1","trims":"none","order":"0"},
  {"name":"cores-4","native":"1","cores":"4","trims":"none","order":"0"}]'
gh run download <run> -n soft-arm-android-log-cores-1 -D boot
scripts/soft-arm-profile.py boot/target/soft-arm-boot/1-translate-0
```

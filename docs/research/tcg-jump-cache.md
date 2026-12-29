# A patched QEMU for software mode: PCID soft TLB banks and a lazily flushed jump cache

Research for [#1654](https://github.com/auto-mobile-oss/simee/issues/1654), which revisits two ideas
[tcg-context-switch.md](tcg-context-switch.md) (#227) and [software-mode-profile.md](software-mode-profile.md) stopped:
a QEMU that keeps a guest's soft TLB across CR3 writes, and a 16× larger jump cache. All numbers are from one host
on 2026-12-02. They are from a small Linux guest, not the Android image (see "What this doesn't cover").

**History.** v0.6.0 was the last release whose emu could run a guest in QEMU (#5252). The build script and the patches are in [that tag](https://github.com/auto-mobile-oss/simee/tree/v0.6.0/scripts/qemu).

## Summary

- **A reproducible patched build exists.** `scripts/qemu-build.sh` downloads the pinned QEMU 11.1.3 tarball (the only
  download, checked against its SHA-256 on every run), applies `scripts/qemu/patches/*.patch` and builds
  `qemu-system-x86_64`; `export EMU_QEMU=$(scripts/qemu-build.sh)` points emu at it. `--no-patches` builds the stock
  release with the same flags, `--also 0002` adds an optional patch. A finished build is reused; its directory name
  holds a hash of the patches, so a changed patch builds beside the old one.
- **PCID banks (patch 0001): process ping-pong 3.2 to 4.3× faster, nothing slower.** Two processes passing a byte
  through pipes went from 4.6k to 15.0k round trips a second (no working set) and from 3.3k to 14.4k (128 pages
  each); threads, one process and a process-spawning loop did not move; `mmstress` found no stale translation.
- **The recovered patch had a flaw, fixed here.** With PCIDs nothing flushes, and QEMU sizes a soft TLB only at a
  flush, so a process that did not switch away kept the smallest table: one process touching 128 pages a message
  ran at 9k round trips a second against 52k (5.5× slower), and two threads at 6k against 15k. The patch now resizes
  a table when a PCID is left and when a table fills past 70% (section 3). The research note's thread numbers did
  not show it; its guest's tables had already grown.
- **The lazy jump cache (patch 0002) works and does not pay.** Raising `TB_JMP_CACHE_BITS` to 16 with an eager
  clear makes this guest's boot 50% longer (10.8 s against 7.2 s) and process ping-pong 30% slower. Flushing by
  bumping a generation (the entry's pointer carries 16 bits of it) removes all of that and gains nothing over the
  stock 4,096 entries on any workload measured. It stays in the tree as an optional patch (`--also 0002`), off by
  default.
- **On Android:** measured since, in [tcg-performance.md](tcg-performance.md): PCID helps scrolling a little, the lazy jump cache loses.

## 1. Method and host

| | |
| --- | --- |
| Host | Firecracker VM, Ubuntu 22.04, kernel 6.1.189, no `/dev/kvm`, 4 vCPUs of an Intel Xeon at 2.2 GHz (the profile's CPU), 3.9 GiB RAM, nothing else running |
| QEMU | 11.1.3 from the release tarball (sha256 5a8289c7…), `--target-list=x86_64-softmmu --enable-slirp`, no docs, GUI or tools, built by `scripts/qemu-build.sh` (the same flags as the profile). Builds: `stock`, `pcid` (0001), `jc` (0002 alone), `pcid+jc` (0001 and 0002), `eager16` (stock with `TB_JMP_CACHE_BITS` 16 and nothing else) |
| Command line | emu's software mode: `-accel tcg,thread=multi -cpu max,-erms,-fsrm,-fzrm,-fsrs,-fsrc`, 4 vCPUs, 1536 MiB, direct kernel boot, serial console |
| Guest | Ubuntu's 5.15.0-204 generic kernel, an initramfs of a static busybox, [tcg-pingpong.c](tcg-pingpong.c) and [tcg-mmstress.c](tcg-mmstress.c). PCID on (`pcid` in `/proc/cpuinfo`, 4 CPUs) only with the 0001 builds; `meltdown: Not affected`, so one PCID per address space |
| Harness | `scripts/qemu/guest-bench.sh`, after `scripts/bench/quiet.sh gate` (it passed before each matrix; the load average was 0.3 to 1.9 at the start); 3 rounds, each boots every build once and the order rotates; medians, ranges in brackets |
| Measures | `boot`: QEMU start to the guest's first message. `idle`: QEMU's `utime+stime` as cores over 40 s after 30 s of settling, the guest asleep. `churn`: the same while the guest starts a process (`true`) and sleeps 50 ms in a loop, about 100 CR3 writes a second, like an idle Android's 125. Ping-pong as in tcg-context-switch.md (round trips a second, 20,000 for two processes and threads, 100,000 for one process). `mmstress` 8 workers for 20 s |

The guest is not the Android image: it has no system_server, no app processes, no graphics. It stands in for what the
patches change (CR3 writes, soft TLB and jump cache behavior) and not for how much of a real guest's time that is.

## 2. Results

Three rounds each, medians (range). `pcid` and `pcid+jc` are the final patch; the flaw of section 3 is fixed in both.

| | stock | `pcid` | `jc` | `pcid+jc` |
| --- | --- | --- | --- | --- |
| Boot to init, s | 7.5 (7.2–7.9) | 7.2 (7.2–7.4) | 7.4 (7.3–7.5) | 7.5 (7.2–7.5) |
| Idle host CPU, cores | 0.026 (0.020–0.029) | 0.021 (0.020–0.029) | 0.025 (0.021–0.026) | 0.020 (0.019–0.021) |
| Process-spawning loop, cores | 0.780 (0.708–0.801) | 0.789 (0.781–0.845) | 0.776 (0.761–0.818) | 0.743 (0.692–0.775) |
| Two processes, no working set, round trips/s | 4.6k (4.4–4.8k) | **15.0k** (13.8–15.3k) | 4.6k (4.4–4.9k) | **15.5k** (15.2–16.1k) |
| Two processes, 128 pages | 3.3k (3.2–3.4k) | **14.4k** (13.2–16.3k) | 3.2k (3.2–3.5k) | **15.5k** (15.1–15.8k) |
| Two threads, none / 128 pages | 15.9k / 15.1k | 13.8k / 15.4k | 16.3k / 15.3k | 16.1k / 15.9k |
| One process, none / 128 pages | 59.7k / 52.7k | 62.2k / 51.5k | 59.3k / 51.6k | 60.4k / 48.3k |
| `mmstress`: passes in 20 s, bad pages | 9.5k, 0 of 5.5M | 9.3k, 0 of 5.4M | 9.3k, 0 of 5.3M | 8.6k, 0 of 4.9M |

- **PCID:** the process ping-pong rises 3.2× (4.3× with a working set) and now equals two threads of one process,
  which is the cost of a context switch with no CR3 write. Everything else is level. `mmstress` found no bad page in the
  12 runs of the four builds (about 5 million pages checked in each) and none in the 9 runs below.
- **Idle and the spawning loop do not move with PCID.** The idle guest costs 0.02 cores on this small guest, and a
  guest that creates and ends processes is dominated by `fork`, `exec` and page faults, not by switches. The
  profile's Android guest idles at 0.6 cores with about 125 CR3 writes a second; the earlier prototype took 10% off
  that. That is the figure that matters for density and it is the one not re-measured (owed).
- **`pcid+jc` ran about 5 to 6% lower on the spawning loop than `pcid`** (0.743 against 0.789, ranges not
  overlapping) **and 8% fewer `mmstress` passes**, neither of which a mechanism explains; with 3 rounds neither is
  taken as a result.
- Boot to init differs by 0.3 s at most. The kernel's own boot, not the Android boot, is what it measures.

### The jump cache

Same guest, three more rounds, stock against the eager 16-bit cache (what #227's profile tried) against the lazy
one (`jc`):

| | stock | `eager16` | `jc` (lazy 16 bits) |
| --- | --- | --- | --- |
| Boot to init, s | 7.2 (7.1–7.2) | **10.8** (10.6–10.8) | 7.3 (7.0–7.8) |
| Idle host CPU, cores | 0.024 | 0.020 | 0.019 |
| Process-spawning loop, cores | 0.785 (0.743–0.794) | 0.763 (0.713–0.764) | 0.733 (0.727–0.812) |
| Two processes, none / 128 pages, round trips/s | 4.3k / 3.3k | **3.0k / 2.3k** | 4.6k / 3.4k |
| Two threads / one process, round trips/s | 15.5k / 58.0k | 18.9k / 70.7k | 15.6k / 63.0k |

Clearing 1 MiB on every flush costs what the profile said (boot +50%, process ping-pong −30%); the generation makes the
flush free again. Without the flush cost the bigger cache is not faster on any measure here: stock and `jc` agree
within noise on boot, the processes and threads. Eager16's thread and one-process rows are faster (18.9k and 70.7k, about 20%): a bigger cache does help a loop that never
flushes, which the pipe loop is, but the processes and the boot are what lose. Lazy16 doesn't keep that help: its
one-process row is +9% here (63.0k against 58.0k) and level in the first set (59.3k against 59.7k), its thread row level
in both, so it is not taken as a gain.

`mmstress` found no bad page in the 9 runs of this set.

So the part of the issue that asked to try the bigger jump cache with a lazy flush is answered for this guest: the loss
goes away and no gain appears. It would have to show on the Android boot (the profile's lookup share is 25 to 30% of vCPU
time, `helper_lookup_tb_ptr` and the hash table). That is owed, so the patch stays optional.

## 3. What the patches do

[0001-tcg-pcid.patch](https://github.com/auto-mobile-oss/simee/blob/v0.6.0/scripts/qemu/patches/0001-tcg-pcid.patch) is the 8-bank patch of tcg-context-switch.md
section 6, deferred write-protect included (version 2 there, "8 banks, deferred"), recovered from the research branch
unchanged except for:

- **Table resizing** (new, `tlb_bank_resize_live_locked`, `tlb_bank_maybe_grow`). QEMU grows or shrinks a soft TLB table
  only when it flushes it (`tlb_mmu_resize_locked`: it aims for 30 to 70% use and can't resize a live table without
  dropping it). With PCIDs, a switch flushes nothing, so a new PCID's tables stayed at the smallest size forever. Now
  the tables of a PCID being left get the resize a flush would give them, and any table that fills past 70% queues a
  resize through `async_run_on_cpu` (so it runs between translation blocks: callers of the fill hold pointers into the
  table, `probe_access_full` for one). A table that changes size starts empty; one that doesn't is untouched. Only when
  the guest has switched PCIDs once (`cpu->tlb_banks`), so a guest without PCID behaves as stock. Without this, one
  process touching 128 pages a message ran at 9.4k round trips a second against 51.7k, and two threads at 6.4k against 14.7k;
  with it, 51.5k and 15.4k.
- A header that names `scripts/qemu-build.sh` and the flaw.

[0002-tcg-jmp-cache-lazy.patch](https://github.com/auto-mobile-oss/simee/blob/v0.6.0/scripts/qemu/optional/0002-tcg-jmp-cache-lazy.patch) makes `TB_JMP_CACHE_BITS` 16
and gives each `CPUJumpCache` a generation. An entry's `tb` pointer carries the generation in its top 16 bits (host
pointers are below 2^48; `tb_jmp_cache_get` and `tb_jmp_cache_put` are the only readers and writers), and
`tcg_flush_jmp_cache` bumps the generation instead of clearing; only when the 16-bit tag wraps is the array cleared. Flushes
of one cache can come from other threads (`tb_jmp_cache_inval_tb` for a `CF_PCREL` block), so the bump and the clearing on
a wrap run under one spin lock, which the vCPU that owns the cache doesn't take; it only reads the generation. It applies
to the stock release and with 0001 (the banks' own clearing of NULL stays valid: an empty entry is zero in every generation).

Correctness evidence is `mmstress` (workers that fork, write-protect, remap and munmap while checking every page) in
every run above: no bad page. The patches have not been run under Android or a long `monkey` session since the table
resizing was added.

## 4. Upstream

Section 5 of tcg-context-switch.md (2026-11-26) is not re-checked against QEMU master: it listed no TCG PCID. The price of an RFC is
there too (its section 7): INVPCID, the CR3 reserved-bit checks, a PCID-aware `tlb_flush` for every caller, tests.
This adds a reason to hold off: the resizing flaw shows the design leans on a TLB policy (resize only at a flush)
that an upstream patch would have to change as well. The benefit measured is process switching only. No RFC was sent.

## 5. What this doesn't cover

- **No Android boot.** The claim "boot did not move" of tcg-context-switch.md (165.2 s against 168.0 s) is for the
  version before the resizing fix; the fixed patch was not run with the Android image, so its boot time, idle host
  CPU (the earlier 0.60 to 0.53 cores) and swipe frame rate are unmeasured. This worker has no KVM, 4 vCPUs and 1.7 GiB
  of disk; an API 36 image doesn't fit. To measure them: `scripts/bench/soft-host.sh --qemu BIN` once with the stock
  build and once with `scripts/qemu-build.sh`'s, on a host with 8 GB of free disk.
- **One kernel** (5.15 with PCID and no INVPCID), one host, 3 rounds. Ranges that overlap are not differences.
- **Not in docs/benchmarks.md.** The guest is not a published workload (docs/benchmarks.md's software-mode rows are
  Android boots), and the harness is not one of `scripts/bench/`'s summarized ones (no `summarize.py check`), so none of
  this is a row there. The quiet-host gate did run before every round.
- **Guests with page-table isolation** use 2 PCIDs per address space; 8 banks hold 4 of them.

## 6. Reproduce

```bash
# at tag v0.6.0, the last with these scripts
export EMU_QEMU=$(scripts/qemu-build.sh)                  # 0001, the PCID banks
scripts/qemu-build.sh --no-patches                        # stock, same flags
scripts/qemu-build.sh --also 0002                         # banks and the lazy jump cache
scripts/qemu-build.sh --only 0002                         # the lazy jump cache alone
# a kernel: any x86_64 bzImage with a built-in serial console and initramfs support, e.g. Ubuntu's
#   apt-get download linux-image-5.15.0-204-generic && dpkg -x ... && cp boot/vmlinuz-* vmlinuz
scripts/qemu/guest-bench.sh --kernel vmlinuz --rounds 3 stock=<stock qemu> pcid=<patched qemu>
# the eager 16-bit cache: the stock tarball with `#define TB_JMP_CACHE_BITS 16` in accel/tcg/tb-jmp-cache.h
```

`scripts/test-qemu-build.sh` (a step of `scripts/check.sh` and `cargo xtask check` at that tag) keeps the three places that pin the
release in step and tests the download check; it builds nothing.

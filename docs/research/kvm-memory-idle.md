# Guest memory, idle cost and halt polling on the x86 board (#4809, #4810)

What backs guest RAM, what an idle guest costs and whether KVM's halt polling needs tuning, on simee's own
x86_64 board, measured 2026-12-24 and 25. Summary: **the defaults stay**. Huge pages for guest RAM cut a boot by
about a third and cost no memory worth naming; halt polling makes no clear difference; an idle guest costs a
little over half of what it does on QEMU, and nothing in it ticks for emu's sake.

API 36 `default`, 4 vCPUs, hosted GitHub runners (4 CPUs, kernel 7.0, KVM itself in a VM), arms taking turns,
medians of 3 rounds. These aren't quiet hosts, so none of this is a [benchmark](../benchmarks.md).

## KSM with four devices

Measured 2026-12-30 ([run 52771145566](https://github.com/auto-mobile-oss/simee/actions/runs/52771145566), the figures are
in [simee#2723](https://github.com/auto-mobile-oss/simee/issues/2723)): four API 36 `google_apis` devices on 16 GB GitHub
runners, `-ksm` against the default, four machines. **`-ksm` stays off.** It saved about 30 % of the host memory the four
took, but on two of the four machines the idle devices then kept nearly every CPU busy and Settings took seconds to start.
Why is not known. `-ksm -thp off` saved no more.

## Huge pages and halt polling

One minute after boot: idle over 30 s, then 30 swipes through Settings. Huge pages are `-thp on`, which
`-thp auto` picks here. The host's own halt polling limit is 200 µs.

Intel Xeon 6973P-C:

| Arm | Boot, ms | Idle, ms/s | Swiping, ms/s | Frame p50 / p90, ms | adb round trip, µs | Memory, MiB |
|---|---|---|---|---|---|---|
| as shipped | 7,967 | 34 | 3,082 | 20 / 29 | 1,016 | 2,345 |
| 4 KiB pages | **13,720** | **72** | 3,107 | **36 / 48** | **3,041** | 2,331 |
| no halt polling | 8,380 | 33 | 2,990 | 19 / 28 | 1,073 | 2,342 |
| halt polling up to 50 µs | 8,382 | 31 | 2,997 | 19 / 28 | 1,061 | 2,327 |
| QEMU board | 15,143 | 76 | 3,148 | 42 / 53 | 3,021 | 2,387 |

AMD EPYC 9V74:

| Arm | Boot, ms | Idle, ms/s | Swiping, ms/s | Frame p50 / p90, ms | adb round trip, µs | Memory, MiB |
|---|---|---|---|---|---|---|
| as shipped | 8,193 | 40 | 2,964 | 18 / 25 | 672 | 2,344 |
| 4 KiB pages | **12,137** | 49 | 3,019 | 19 / 27 | 689 | 2,335 |
| no halt polling | 8,378 | 36 | 2,829 | 17 / 21 | 601 | 2,337 |
| halt polling up to 50 µs | 8,383 | 35 | 2,758 | 17 / 21 | 600 | 2,342 |
| QEMU board | 13,338 | 57 | 2,988 | 18 / 26 | 633 | 2,382 |

Bold: every round was worse than every round as shipped, by more than 3%. Idle and swiping are the CPU time of
emu and its children; memory is their PSS after the swipes.

- **Most of what the QEMU path loses is page size.** With 4 KiB pages our board performs much like QEMU, whose guest
  RAM is shared memory. These hosts' `shmem_enabled` is `never`, so shared memory gets no huge pages.
- **Faults.** An [earlier run](https://github.com/auto-mobile-oss/simee/actions/runs/51628665515) counted 15,144 nested page
  faults to boot completed with huge pages and 607,820 without. That boot was 4.5 s shorter, which is about 8 µs a
  fault, so filling RAM before the boot could save about 0.1 s of what is left. It isn't done.
- **Five idle minutes** later, memory was 2,318 MiB with huge pages and 2,315 without (same run).
- **Halt polling** stays at the host's setting, which is the whole machine's and not emu's to change. On AMD, less
  polling looks slightly cheaper while swiping, but the rounds overlap.

## Idle, five minutes after boot

Over 60 s, KVM's own counters and each thread's wake-ups, once on each of two machines:

| A second | Our board | QEMU board |
|---|---|---|
| CPU time, all threads | 31 and 33 ms | 52 and 60 ms |
| Thread wake-ups | 347 and 372 | 648 and 644 |
| VM exits | 954 and 1,108 | 1,168 and 1,201 |
| of them, halts | 237 and 262 | 250 and 249 |
| of them, MMIO | 17 and 17 | 1 and 1 |

- **No legacy timer runs.** The PIT, HPET and RTC have nothing armed, and the timer thread doesn't wake at all.
- **The one periodic exit looks like the guest's sensors.** emu's sensor thread wakes 15.2 times a second, on both boards,
  and that would be 15 of the 17 MMIO exits. The exits' addresses weren't recorded.
- **emu's own wake-ups** are mostly one thread waking 60 times a second, the display's refresh rate, and `vsock`'s (31).

## Not measured

- Guest RAM in shared memory on a host that gives shared memory huge pages.
- Halt polling with several devices on one host.
- A host whose KVM isn't in a VM itself.

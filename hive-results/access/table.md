## access, 8 rounds, on Intel(R) Xeon(R) Processor @ 2.20GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | soft-base | soft-head | soft-head / soft-base |  |
|---|---|---|---|---|
| first boot, s | 221.6 (221.4, 221.7, 221.3, 219.9, 214.5, 225.7, 226, 229) | 224.2 (220.3, 219.9, 225.6, 227, 216.4, 222.8, 241.7, 237) | 1.01 | level or not shown |
| first boot, host CPU seconds | 414.7 (413.2, 411.9, 416.1, 408.3, 401.3, 421.8, 419.2, 426.8) | 417.1 (415.1, 411.1, 419.1, 420.4, 405, 407.7, 454, 449.1) | 1.01 | level or not shown |
| second boot, s | 80.9 (83.94, 79.93, 84.33, 78.86, 77.29, 80.74, 81.07, 83.19) | 80.48 (81.22, 79.78, 80.68, 82.62, 77.54, 78.56, 88.14, 80.27) | 0.99 | level or not shown |
| second boot, host CPU seconds | 187.7 (194.2, 183, 194.9, 182.7, 179.9, 186.9, 188.4, 194.5) | 186.8 (188.4, 181.6, 187.3, 192.9, 177.9, 182.1, 206, 186.2) | 1.00 | level or not shown |
| adb push of 200 MB, MiB/s | 102.6 (105.6, 102.7, 97.48, 106.4, 105.8, 102.6, 91.79, 98.35) | 100.7 (100.5, 104.6, 99.6, 102.5, 99.44, 110.8, 100.9, 100.4) | 0.98 | level or not shown |
| *Only to explain:* | | | | |
| the host's own other guests took, s of CPU | 0.045 (0.035, 0.04, 0.06, 0.05, 0.035, 0.045, 0.045, 0.05) | 0.0425 (0.04, 0.04, 0.045, 0.04, 0.05, 0.035, 0.065, 0.045) | 0.94 |  |
| to stop, s | 0.2777 (0.2735, 0.2219, 0.3885, 0.2819, 0.3799, 0.2966, 0.2482, 0.2463) | 0.2891 (0.2499, 0.3498, 0.274, 0.2738, 0.3267, 0.3042, 0.4259, 0.2291) | 1.04 |  |
| all vCPUs' counters at the end of first: blocks, thousands | 6178 (6160, 6209, 6168, 6184, 6177, 6159, 6178, 6188) | 6175 (6192, 6207, 6187, 6145, 6147, 6153, 6162, 6193) | 1.00 |  |
| all vCPUs' counters at the end of first: lookups, thousands | 3.237e+04 (3.243e+04, 3.231e+04, 3.201e+04, 3.167e+04, 3.076e+04, 3.356e+04, 3.339e+04, 3.249e+04) | 3.214e+04 (3.249e+04, 3.199e+04, 3.187e+04, 3.188e+04, 3.199e+04, 3.228e+04, 3.239e+04, 3.242e+04) | 0.99 |  |
| all vCPUs' counters at the end of first: entries, thousands | 6.286e+04 (6.277e+04, 6.294e+04, 6.278e+04, 6.231e+04, 6.12e+04, 6.455e+04, 6.58e+04, 6.296e+04) | 6.332e+04 (6.407e+04, 6.316e+04, 6.284e+04, 6.276e+04, 6.484e+04, 6.268e+04, 6.349e+04, 6.35e+04) | 1.01 |  |
| from a completed boot until it uses less than a core, s | 45.41 (45.39, 45.41, 45.45, 50.4, 40.33, 50.46, 45.39, 45.4) | 50.4 (50.43, 45.42, 45.38, 45.4, 50.4, 50.4, 50.43, 50.45) | 1.11 |  |
| all vCPUs' counters at the end of econd: blocks, thousands | 6137 (6137, 6118, 6124, 6135, 6144, 6137, 6149, 6157) | 6132 (6086, 6125, 6144, 6143, 6113, 6090, 6160, 6140) | 1.00 |  |
| all vCPUs' counters at the end of econd: lookups, thousands | 4.363e+04 (4.216e+04, 4.42e+04, 4.306e+04, 4.227e+04, 4.556e+04, 4.3e+04, 4.46e+04, 4.494e+04) | 4.249e+04 (4.214e+04, 4.256e+04, 4.235e+04, 4.335e+04, 4.173e+04, 4.241e+04, 4.408e+04, 4.367e+04) | 0.97 |  |
| all vCPUs' counters at the end of econd: entries, thousands | 8.609e+04 (8.407e+04, 8.648e+04, 8.571e+04, 8.469e+04, 8.769e+04, 8.515e+04, 8.723e+04, 8.73e+04) | 8.478e+04 (8.386e+04, 8.463e+04, 8.493e+04, 8.527e+04, 8.409e+04, 8.409e+04, 8.738e+04, 8.652e+04) | 0.98 |  |


**Host: renderer**

- soft-base: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.28/lib64 (x16)
- soft-head: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.28/lib64 (x16)

**The guest's CPU, as emu says**

- soft-base: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x16)
- soft-head: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x16)

**emu's trouble**

- soft-base: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x16)
- soft-head: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x16)

**Guest: clock source**

- soft-base: tsc (x8)
- soft-head: tsc (x8)

**Guest: ro.hw_timeout_multiplier**

- soft-base: 10 (x8)
- soft-head: 10 (x8)

**Guest: CPU flags**

- soft-base: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 ht syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x8)
- soft-head: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 ht syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x8)

**Guest: CPUs, memory**

- soft-base: 4 MemTotal:        2019572 kB (x3); 4 MemTotal:        2019564 kB (x2); 4 MemTotal:        2019568 kB (x2); 4 MemTotal:        2019580 kB
- soft-head: 4 MemTotal:        2019568 kB (x3); 4 MemTotal:        2019572 kB (x5)

**The disk of the second boots**

- all: made by one first boot of `soft-base` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: base = ea98abeb727b6832badc5d49567445efeeb32674 head = 059f43cac616152cb94cedaed7fbd34cc00bdbdc

**The host**: 32 boots, all behind the quiet gate, 31 of them after a wait; most steal in one: 0.01 % of the CPU time (access-soft-base-3-first). Each boot is in boots.tsv.

**What didn't work**

- round 1, soft-base, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 1, soft-head, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 2, soft-base, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 2, soft-head, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 3, soft-base, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 3, soft-head, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 4, soft-base, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 4, soft-head, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 5, soft-base, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 5, soft-head, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 6, soft-base, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 6, soft-head, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 7, soft-base, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 7, soft-head, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 8, soft-base, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 8, soft-head, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 

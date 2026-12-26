## work, 5 of 5 rounds, on Intel(R) Xeon(R) Processor @ 3.60GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | qemu | soft | soft / qemu |  |
|---|---|---|---|---|
| adb shell echo, ms | 141.8 (150.6, 141.8, 140.8, 143.2, 136.9) | 131.4 (121.3, 131.4, 119.5, 146.1, 134) | 0.93 | level or not shown |
| adb shell pm list packages, ms | 471.1 (488.5, 490, 471.1, 420.7, 421.6) | 435.8 (433.3, 438.4, 458.5, 435.8, 419.1) | 0.93 | too noisy |
| adb push, MiB/s | 46.07 (46.22, 28.36, 47.09, 46.07, 36.26) | 85.49 (90.94, 53.74, 85.58, 85.49, 77.68) | 1.86 | too noisy |
| adb pull, MiB/s | 54.33 (54.09, 46.37, 54.33, 58.99, 70.97) | 97.63 (92.55, 97.63, 99.63, 84.61, 137.5) | 1.80 | **better** |
| adb install of a 39 MB app, s | 2.504 (2.182, 2.504, 2.444, 2.697, 2.974) | 1.735 (1.73, 1.735, 1.748, 1.583, 1.889) | 0.69 | too noisy |
| dex2oat: the launcher to `speed`, s | 21.13 (18.26, 23.32, 19.77, 21.13, 26.34) | 14.74 (15.84, 14.74, 13.75, 13.52, 18.74) | 0.70 | too noisy |
| a shell loop of 100,000, ms | 7363 (7504, 9030, 7363, 6700, 7275) | 2854 (2790, 2871, 2854, 3011, 2603) | 0.39 | **better** |
| 4 md5 of 64 MiB at once, ms | 1230 (1215, 1148, 1230, 1245, 1858) | 1169 (1169, 1130, 1125, 1179, 1578) | 0.95 | level or not shown |
| integer: a bytecode interpreter's step, ns | 12.95 (12.54, 13.31, 13.66, 12.62, 12.95) | 79.18 (84.28, 79.18, 77.51, 77.43, 80.85) | 6.12 | **worse** |
| integer: a SHA-256 round in C, ns | 7.055 (7.055, 6.725, 7.445, 7.098, 7.027) | 5.767 (6.136, 5.76, 5.802, 5.767, 5.747) | 0.82 | **better** |
| floating point: SSE matrix product, a multiply-add, ns | 15.26 (15.23, 15.26, 15.26, 15.26, 15.26) | 0.375 (0.375, 0.392, 0.386, 0.368, 0.368) | 0.02 | **better** |
| floating point: libm's sin, exp and pow, ns | 994.1 (955.4, 911.1, 1279, 1100, 994.1) | 120.4 (134.9, 115.9, 124.5, 120.4, 110.7) | 0.12 | **better** |
| memory: a random load in 64 MiB, ns | 132.4 (131, 129.6, 157.9, 132.4, 148.9) | 225.1 (215, 227.1, 210.4, 225.5, 225.1) | 1.70 | **worse** |
| kernel: a system call, ns | 519.9 (512.9, 476.2, 519.9, 556, 915.7) | 349.3 (303.4, 349.3, 360.2, 373.4, 302.9) | 0.67 | too noisy |
| kernel: a page fault, new page, ns | 1.551e+04 (1.833e+04, 1.551e+04, 1.5e+04, 1.517e+04, 1.628e+04) | 1.091e+04 (1.059e+04, 1.123e+04, 1.368e+04, 1.091e+04, 9818) | 0.70 | **better** |
| kernel: fork and exec of true, ns | 1.246e+08 (1.246e+08, 1.297e+08, 1.433e+08, 9.909e+07, 1.047e+08) | 1.272e+08 (1.272e+08, 1.457e+08, 1.498e+08, 1.268e+08, 1.245e+08) | 1.02 | too noisy |
| new code: first run, a function, ns | 1188 (974.8, 1372, 1432, 1046, 1188) | 2.708e+04 (2.708e+04, 2.808e+04, 3.334e+04, 2.41e+04, 2.66e+04) | 22.80 | too noisy |
| java: arithmetic on arrays, first pass, ms | 59.29 (59.29, 61.08, 59, 60.24, 57.36) | 54.23 (66.08, 41.22, 41.67, 77.37, 54.23) | 0.91 | too noisy |
| java: arithmetic on arrays, later passes, ms | 23.41 (21.97, 22.89, 23.41, 23.42, 24.42) | 5.117 (4.998, 5.428, 5.084, 6.032, 5.117) | 0.22 | **better** |
| java: hash maps and strings, later passes, ms | 30.04 (24.73, 30.16, 30.04, 27.59, 36.68) | 22.67 (20.02, 22.67, 21.52, 24.7, 37.35) | 0.75 | too noisy |
| *Only to explain:* | | | | |
| from a completed boot until it uses less than a core, s | 70.51 (65.55, 75.6, 65.53, 70.54, 70.51) | 40.33 (40.33, 40.32, 50.37, 40.29, 45.34) | 0.57 |  |
| adb shell getprop, ms | 216 (205.7, 232.5, 227.5, 216, 207.3) | 224.4 (220.2, 221, 224.4, 253.5, 228.8) | 1.04 |  |
| adb shell am start, ms | 492.8 (492.8, 711.6, 481, 414.3, 541.6) | 624.7 (624.7, 812.7, 550.9, 528.6, 629.1) | 1.27 |  |
| adb shell dumpsys activity, ms | 347.5 (285.5, 559.2, 266.7, 347.5, 373) | 305.4 (323.8, 356.9, 292.8, 302.5, 305.4) | 0.88 |  |
| integer: xorshift and multiply, ns | 2.522 (2.522, 2.488, 2.595, 2.408, 2.772) | 1.772 (1.68, 1.772, 1.774, 1.781, 1.702) | 0.70 |  |
| integer: the same on 4 threads, ns | 3.164 (3.301, 3.164, 2.878, 3.083, 3.611) | 2.016 (1.953, 2.691, 2.016, 1.907, 2.233) | 0.64 |  |
| integer: 64 bit division, ns | 12.76 (12.5, 12.98, 13.23, 12.76, 12.38) | 8.055 (8.005, 8.16, 8.055, 8.093, 8.028) | 0.63 |  |
| integer: quicksort, an element, ns | 163.2 (177.5, 161.8, 159.4, 163.2, 163.4) | 121.8 (122.2, 121.8, 123.4, 120.2, 120.2) | 0.75 |  |
| integer: libc's qsort, an element, ns | 558.5 (581.7, 539.7, 558.5, 571.6, 549.8) | 405.8 (423.3, 389, 419.5, 405.8, 393.5) | 0.73 |  |
| integer: a call and return, ns | 7.961 (8.257, 7.708, 8.158, 7.961, 7.791) | 4.843 (4.915, 4.727, 4.843, 4.699, 4.852) | 0.61 |  |
| integer: a call through a table, ns | 11.76 (11.47, 11.87, 12.52, 11.47, 11.76) | 9.299 (10.21, 9.015, 9.724, 9.261, 9.299) | 0.79 |  |
| integer: a bytecode step, operations 32 bytes apart, ns | 8.415 (8.098, 8.895, 8.552, 8.139, 8.415) | 14.17 (14.56, 10.4, 7.6, 14.84, 14.17) | 1.68 |  |
| strings: repe cmpsw of 16 characters, ns | 111.7 (111.7, 143.5, 110.9, 114.5, 110.1) | 32.04 (33.5, 32.11, 32, 32.04, 31.8) | 0.29 |  |
| strings: the same in a loop, ns | 230.7 (219.6, 233.1, 230.7, 241.5, 224.9) | 84.49 (87.61, 83.68, 83.87, 84.49, 86.71) | 0.37 |  |
| floating point: scalar, a step of an orbit, ns | 89.39 (90.8, 86.29, 102.6, 85.89, 89.39) | 15.02 (14.99, 15.02, 15.86, 15.07, 14.97) | 0.17 |  |
| floating point: the same on 4 threads, ns | 15.88 (15.88, 15.65, 16.43, 15.7, 18.11) | 0.511 (0.455, 0.462, 0.511, 0.515, 0.775) | 0.03 |  |
| memory: copy 32 MiB, a KiB, ns | 530.5 (492, 575.4, 528, 579.2, 530.5) | 389.2 (381.4, 392.7, 447.8, 381.5, 389.2) | 0.73 |  |
| memory: copy 4 KiB, a KiB, ns | 487.1 (461.9, 461.2, 487.1, 496.2, 854.6) | 191.2 (185.8, 191.3, 203.4, 191.2, 187.3) | 0.39 |  |
| memory: copy 64 bytes, ns | 50.91 (49.88, 50.17, 50.91, 51.86, 76.95) | 24.93 (24.44, 24.93, 27.9, 24.61, 25.21) | 0.49 |  |
| memory: set 32 MiB, a KiB, ns | 141.4 (139.8, 137.4, 142.5, 143.6, 141.4) | 86.34 (85.54, 89.06, 86.34, 83.75, 88.75) | 0.61 |  |
| memory: strlen and strchr of 1 KiB, ns | 4834 (4834, 4593, 5040, 4801, 4991) | 2201 (2187, 2317, 2201, 2080, 2231) | 0.46 |  |
| kernel: clock_gettime, ns | 85.52 (81.23, 91.56, 85.14, 85.52, 86.03) | 77.83 (77.64, 77.83, 83.21, 77.55, 79.06) | 0.91 |  |
| kernel: a byte through a pipe to a process and back, ns | 4.033e+05 (4.033e+05, 3.721e+05, 4.209e+05, 7.991e+05, 3.135e+05) | 2.332e+05 (2.98e+05, 2.054e+05, 2.623e+05, 2.332e+05, 1.496e+05) | 0.58 |  |
| kernel: mprotect twice, ns | 2.436e+04 (2.264e+04, 2.787e+04, 2.436e+04, 1.501e+04, 2.521e+04) | 1.147e+04 (1.15e+04, 1.079e+04, 1.147e+04, 1.242e+04, 1.067e+04) | 0.47 |  |
| kernel: fork and exit, ns | 3.07e+07 (3.44e+07, 2.786e+07, 3.797e+07, 3.07e+07, 2.428e+07) | 2.046e+07 (2.227e+07, 2.028e+07, 2.046e+07, 2.092e+07, 1.833e+07) | 0.67 |  |
| threads: an atomic add, alone, ns | 13.73 (13.73, 14, 14.22, 13.39, 13.6) | 7.128 (7.138, 7.404, 7.108, 7.128, 7.096) | 0.52 |  |
| threads: an atomic add, 4 at once, ns | 99.54 (104.3, 96.36, 94.25, 99.54, 102) | 60.76 (60.6, 60.76, 59.84, 61.58, 67.85) | 0.61 |  |
| threads: a mutex, 4 at once, ns | 645 (639.6, 618.8, 650.9, 645, 928.7) | 399 (410.5, 399, 385.8, 398.4, 505.1) | 0.62 |  |
| memory: a random load in 256 KiB, ns | 13.38 (9.772, 14.05, 13.39, 13.38, 10.44) | 13.95 (13.95, 10.83, 13.95, 10.14, 14.27) | 1.04 |  |
| memory: a random load in 4 MiB, ns | 27.51 (23.48, 27.51, 25.55, 28.02, 58.09) | 67.95 (67.95, 92.09, 33.69, 33.72, 70.33) | 2.47 |  |
| new code: dlopen, ms | 3.523 (3.19, 5.841, 3.523, 2.778, 3.985) | 2.086 (2.094, 5.163, 2.042, 1.994, 2.086) | 0.59 |  |
| new code: second run, ns | 1051 (851, 1051, 1195, 1051, 985.2) | 1.404e+04 (1.236e+04, 1.404e+04, 1.273e+04, 1.413e+04, 1.452e+04) | 13.36 |  |
| new code: later runs, ns | 983.3 (739.8, 1010, 983.3, 804, 1010) | 668.5 (679.9, 668.5, 522.9, 524.3, 725.7) | 0.68 |  |
| java: hash maps and strings, first pass, ms | 79.79 (75.53, 79.79, 80.07, 72.88, 93.42) | 73.76 (73.76, 70.13, 77.46, 83.76, 71.48) | 0.92 |  |
| java: sorting strings, first pass, ms | 45.28 (45.28, 44.84, 54.24, 41.27, 50.31) | 35.12 (35.91, 32.88, 34.12, 42.78, 35.12) | 0.78 |  |
| java: sorting strings, later passes, ms | 43.32 (43.32, 42.47, 55.44, 41.54, 72.44) | 37.84 (33.03, 37.84, 33.48, 38.15, 46.67) | 0.87 |  |
| java: allocating trees, first pass, ms | 31.24 (30.82, 31.04, 33.75, 31.24, 33.98) | 30.39 (31.16, 29.28, 30.39, 33.96, 29.68) | 0.97 |  |
| java: allocating trees, later passes, ms | 11.79 (11.79, 16.35, 10.87, 11.5, 12.77) | 8.298 (7.888, 8.175, 9.458, 9.264, 8.298) | 0.70 |  |
| adb install of a 4 MB app, s | 1.976 (1.597, 1.993, 1.976, 1.837, 2.218) | 1.08 (1.122, 1.024, 1.069, 1.08, 1.274) | 0.55 |  |
| dex2oat: an app with 11 MB of dex (debuggable, so ART only verifies it), s | 4.513 (4.065, 4.86, 4.513, 4.293, 5.302) | 3.716 (3.714, 3.716, 3.894, 3.445, 3.873) | 0.82 |  |
| the guest's clock against the host's, % | 99.91 (99.81, 99.84, 99.94, 99.92, 99.91) | 99.93 (100, 100, 99.93, 99.91, 99.91) | 1.00 |  |
| the host's own other guests took, s of CPU | 0.44 (0.44, 6.13, 0.44, 0.37, 0.39) | 0.22 (0.22, 0.22, 0.26, 0.28, 0.12) | 0.50 |  |
| to stop, s | 10.45 (10.45, 10.4, 10.45, 10.45, 10.39) | 0.2683 (0.2172, 0.2693, 0.2698, 0.2683, 0.1169) | 0.03 |  |
| all vCPUs' counters at the end of oft-1: blocks, thousands | none | 9020 (9020) |  |  |
| all vCPUs' counters at the end of oft-1: lookups, thousands | none | 6.046e+04 (6.046e+04) |  |  |
| all vCPUs' counters at the end of oft-1: entries, thousands | none | 1.204e+05 (1.204e+05) |  |  |
| all vCPUs' counters at the end of oft-2: blocks, thousands | none | 9044 (9044) |  |  |
| all vCPUs' counters at the end of oft-2: lookups, thousands | none | 5.837e+04 (5.837e+04) |  |  |
| all vCPUs' counters at the end of oft-2: entries, thousands | none | 1.176e+05 (1.176e+05) |  |  |
| all vCPUs' counters at the end of oft-3: blocks, thousands | none | 9019 (9019) |  |  |
| all vCPUs' counters at the end of oft-3: lookups, thousands | none | 5.987e+04 (5.987e+04) |  |  |
| all vCPUs' counters at the end of oft-3: entries, thousands | none | 1.188e+05 (1.188e+05) |  |  |
| all vCPUs' counters at the end of oft-4: blocks, thousands | none | 9057 (9057) |  |  |
| all vCPUs' counters at the end of oft-4: lookups, thousands | none | 5.922e+04 (5.922e+04) |  |  |
| all vCPUs' counters at the end of oft-4: entries, thousands | none | 1.194e+05 (1.194e+05) |  |  |
| all vCPUs' counters at the end of -try2: blocks, thousands | none | 9063 (9063) |  |  |
| all vCPUs' counters at the end of -try2: lookups, thousands | none | 6.494e+04 (6.494e+04) |  |  |
| all vCPUs' counters at the end of -try2: entries, thousands | none | 1.239e+05 (1.239e+05) |  |  |


**Host: renderer**

- qemu: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x5)
- soft: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x5)

**The guest's CPU, as emu says**

- qemu: emu: software mode: QEMU 11.1 at /workspaces/x86-hive/sdk/simee/qemu/simee-2026.12.24.1/bin/qemu-system-x86_64, guest CPU on TCG (-accel off); /dev/kvm: No such file or directory, 0 KVM files held (x5)
- soft: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x5)

**Guest: clock source**

- qemu: tsc (x5)
- soft: tsc (x5)

**Guest: ro.hw_timeout_multiplier**

- qemu: 10 (x5)
- soft: 10 (x5)

**Guest: CPU flags**

- qemu: fpu de pse tsc msr pae mce cx8 apic sep mtrr pge mca cmov pat pse36 clflush acpi mmx fxsr sse sse2 ss ht syscall nx mmxext pdpe1gb rdtscp lm 3dnowext 3dnow nopl cpuid pni pclmulqdq monitor ssse3 fma cx16 pcid sse4_1 sse4_2 x2apic movbe popcnt aes xsave avx f16c rdrand hypervisor lahf_lm cmp_legacy svm cr8_legacy abm sse4a 3dnowprefetch vmmcall fsgsbase bmi1 avx2 smep bmi2 mpx rdseed adx smap clflushopt clwb sha_ni xsaveopt xgetbv1 xsaveerptr wbnoinvd arat npt vgif umip pku ospke vaes rdpid (x5)
- soft: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 ht syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x5)

**Guest: CPUs, memory**

- qemu: 4 MemTotal:        2019376 kB; 4 MemTotal:        2019380 kB (x3); 4 MemTotal:        2019384 kB
- soft: 4 MemTotal:        2019584 kB; 4 MemTotal:        2019568 kB (x2); 4 MemTotal:        2019564 kB; 4 MemTotal:        2019572 kB

**Guest: renderer**

- qemu: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)
- soft: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)

**the load's clock against the host's**

- qemu: 0.97 (x5)
- soft: 0.98 (x5)

**emu's trouble**

- qemu: emu: /workspaces/x86-hive/sdk/simee/qemu/simee-#.12.24.1/bin/qemu-system-x86_64 -nodefaults -no-user-config -display none -M pc,memory-backend=mem -accel tcg,th (x5); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-as.sock","type":"unix"},"x-no-posted-writes":true}: war (x5); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-pipe.sock","type":"unix"},"x-no-posted-writes":true,"ad (x5); emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x5)
- soft: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x5)

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28

**The host**: 10 boots, all behind the quiet gate, 9 of them after a wait; most steal in one: 0.43 % of the CPU time (work-qemu-2). Each boot is in boots.tsv.

**Thrown away for steal**, over 1.0 % in a boot (cells, not boots): qemu 0, soft 1

- round 5, soft, try 1: 1.18 %

**What didn't work**

- nothing

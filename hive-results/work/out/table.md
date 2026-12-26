## work, 3 rounds, on Intel(R) Xeon(R) Processor @ 3.60GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | qemu | soft | soft-copies | soft / qemu |  | soft-copies / soft |  |
|---|---|---|---|---|---|---|---|
| adb shell echo, ms | 134 (124.1, 134, 150.8) | 151.8 (151.8, 168.2, 143.7) | 123.3 (123.3, 123.2, 128.6) | 1.13 | level or not shown | 0.81 | **better** |
| adb shell pm list packages, ms | 462.8 (462.8, 705, 455.8) | 500.7 (461.8, 563.2, 500.7) | 430.2 (396.6, 430.2, 436.9) | 1.08 | too noisy | 0.86 | too noisy |
| adb push, MiB/s | 37.42 (37.42, 24.64, 40.25) | 52.14 (52.09, 54.91, 52.14) | 63.5 (63.5, 69.65, 46.72) | 1.39 | too noisy | 1.22 | too noisy |
| adb pull, MiB/s | 60.97 (56.91, 60.97, 76.23) | 105.3 (102.7, 105.3, 122.5) | 93.09 (93.09, 94.77, 77.68) | 1.73 | too noisy | 0.88 | **worse** |
| adb install of a 39 MB app, s | 2.916 (2.916, 5.045, 2.707) | 2.507 (2.507, 2.9, 1.847) | 2.032 (2.032, 1.844, 2.863) | 0.86 | too noisy | 0.81 | too noisy |
| dex2oat: the launcher to `speed`, s | 35.55 (35.55, 37.04, 29.13) | 20.21 (23.64, 20.21, 15.41) | 15.63 (15.63, 15.63, 25.19) | 0.57 | too noisy | 0.77 | too noisy |
| a shell loop of 100,000, ms | 7793 (7793, 8446, 7510) | 3432 (3432, 3751, 3309) | 3012 (3009, 3012, 3649) | 0.44 | **better** | 0.88 | too noisy |
| 4 md5 of 64 MiB at once, ms | 2271 (2290, 2271, 1891) | 1674 (1359, 1674, 1770) | 1303 (1303, 1229, 1707) | 0.74 | too noisy | 0.78 | too noisy |
| integer: a bytecode interpreter's step, ns | 13.86 (17.34, 13.86, 13.84) | 91 (91, 92.88, 88.73) | 84.82 (84.82, 83.82, 85.77) | 6.57 | **worse** | 0.93 | **better** |
| integer: a SHA-256 round in C, ns | 10.99 (11.51, 10.99, 8.039) | 7.372 (6.21, 7.808, 7.372) | 6.155 (6.503, 6.069, 6.155) | 0.67 | too noisy | 0.83 | level or not shown |
| floating point: SSE matrix product, a multiply-add, ns | 15.88 (15.88, 15.91, 15.25) | 0.429 (0.422, 0.522, 0.429) | 0.389 (0.389, 0.384, 0.646) | 0.03 | **better** | 0.91 | too noisy |
| floating point: libm's sin, exp and pow, ns | 1469 (1469, 2020, 1187) | 133 (133, 172.4, 125.2) | 119.3 (118.4, 119.3, 120.8) | 0.09 | too noisy | 0.90 | too noisy |
| memory: a random load in 64 MiB, ns | 247.8 (295.2, 247.8, 147.9) | 393 (393, 464.8, 247.3) | 250.3 (228.9, 250.3, 398.4) | 1.59 | too noisy | 0.64 | too noisy |
| kernel: a system call, ns | 624.1 (601.7, 646.8, 624.1) | 382.5 (382.5, 518.9, 338.5) | 331 (331, 329.8, 372.6) | 0.61 | too noisy | 0.87 | too noisy |
| kernel: a page fault, new page, ns | 2.195e+04 (2.195e+04, 2.363e+04, 1.851e+04) | 1.499e+04 (1.499e+04, 2.339e+04, 1.135e+04) | 1.358e+04 (1.207e+04, 1.358e+04, 2.255e+04) | 0.68 | too noisy | 0.91 | too noisy |
| kernel: fork and exec of true, ns | 1.458e+08 (2.69e+08, 1.458e+08, 1.419e+08) | 1.542e+08 (2.136e+08, 1.458e+08, 1.542e+08) | 1.281e+08 (1.151e+08, 1.281e+08, 1.932e+08) | 1.06 | too noisy | 0.83 | too noisy |
| new code: first run, a function, ns | 2092 (2392, 2092, 1107) | 3.514e+04 (3.514e+04, 3.755e+04, 2.773e+04) | 2.933e+04 (2.933e+04, 1.812e+04, 3.105e+04) | 16.79 | too noisy | 0.83 | too noisy |
| java: arithmetic on arrays, first pass, ms | 71.29 (76.75, 71.29, 68.06) | 68.8 (68.8, 81.22, 44.25) | 53.33 (53.33, 45.93, 90.84) | 0.97 | too noisy | 0.78 | too noisy |
| java: arithmetic on arrays, later passes, ms | 26.79 (26.79, 34.02, 26.39) | 9.087 (9.087, 12.17, 5.306) | 5.297 (5.293, 5.297, 8.735) | 0.34 | too noisy | 0.58 | too noisy |
| java: hash maps and strings, later passes, ms | 37.72 (37.72, 48.94, 35.35) | 49.14 (49.14, 78.73, 22.71) | 23.62 (23.16, 23.62, 49.19) | 1.30 | too noisy | 0.48 | too noisy |
| *Only to explain:* | | | | | | | |
| from a completed boot until it uses less than a core, s | 85.65 (85.84, 85.65, 70.5) | 40.36 (40.32, 40.36, 50.44) | 50.38 (45.37, 50.45, 50.38) | 0.47 |  | 1.25 |  |
| adb shell getprop, ms | 235.9 (235.9, 235.9, 214.1) | 249.2 (225.2, 321.8, 249.2) | 219.3 (219.3, 199.4, 238.8) | 1.06 |  | 0.88 |  |
| adb shell am start, ms | 804.5 (804.5, 873.4, 541.7) | 830.9 (830.9, 719.1, 856.6) | 644.8 (644.8, 573.8, 698.8) | 1.03 |  | 0.78 |  |
| adb shell dumpsys activity, ms | 598.2 (598.2, 790.8, 570.6) | 499 (499, 464.3, 623.2) | 398.1 (392.4, 398.1, 478.4) | 0.83 |  | 0.80 |  |
| integer: xorshift and multiply, ns | 2.638 (2.638, 2.933, 2.532) | 1.909 (1.706, 2.061, 1.909) | 1.879 (1.878, 1.879, 2.407) | 0.72 |  | 0.98 |  |
| integer: the same on 4 threads, ns | 3.8 (3.797, 3.8, 3.804) | 2.169 (2.169, 3.406, 2.158) | 2.21 (2.016, 2.21, 3.362) | 0.57 |  | 1.02 |  |
| integer: 64 bit division, ns | 16.37 (16.37, 18.78, 14.03) | 9.005 (9.005, 9.228, 8.726) | 8.759 (8.574, 8.887, 8.759) | 0.55 |  | 0.97 |  |
| integer: quicksort, an element, ns | 184.6 (259.5, 184.6, 183) | 132.4 (132.4, 149.9, 129.3) | 139.5 (125.3, 139.5, 143.2) | 0.72 |  | 1.05 |  |
| integer: libc's qsort, an element, ns | 781.3 (781.3, 891.6, 709.1) | 452.6 (452.6, 469.5, 443.4) | 424.5 (410.3, 426.4, 424.5) | 0.58 |  | 0.94 |  |
| integer: a call and return, ns | 11.89 (11.89, 13.4, 8.818) | 5.333 (5.26, 5.712, 5.333) | 4.976 (4.929, 5.242, 4.976) | 0.45 |  | 0.93 |  |
| integer: a call through a table, ns | 17.87 (17.87, 20.05, 14.1) | 10.22 (9.418, 12.4, 10.22) | 9.334 (9.334, 9.108, 13.24) | 0.57 |  | 0.91 |  |
| integer: a bytecode step, operations 32 bytes apart, ns | 10.96 (12.77, 10.96, 10.2) | 9.662 (16.37, 7.038, 9.662) | 10.84 (14.8, 10.78, 10.84) | 0.88 |  | 1.12 |  |
| strings: repe cmpsw of 16 characters, ns | 131.1 (180.7, 131.1, 77.97) | 37.41 (39.58, 37.41, 35.9) | 33.37 (33.33, 33.37, 35.48) | 0.29 |  | 0.89 |  |
| strings: the same in a loop, ns | 284.9 (391.5, 284.9, 191.2) | 118.9 (96.1, 133.1, 118.9) | 96.01 (96.01, 89.37, 108.5) | 0.42 |  | 0.81 |  |
| floating point: scalar, a step of an orbit, ns | 116.5 (116.5, 151.4, 98.86) | 15.79 (15.44, 15.79, 16.43) | 15.23 (15.23, 15.2, 15.54) | 0.14 |  | 0.96 |  |
| floating point: the same on 4 threads, ns | 21.63 (34.32, 21.63, 18.48) | 0.777 (0.733, 0.777, 0.99) | 0.603 (0.488, 0.603, 0.858) | 0.04 |  | 0.78 |  |
| memory: copy 32 MiB, a KiB, ns | 628.2 (664.9, 628.2, 568.9) | 444.9 (437.3, 586.7, 444.9) | 418 (381.4, 418, 499.5) | 0.71 |  | 0.94 |  |
| memory: copy 4 KiB, a KiB, ns | 576.9 (599.1, 576.9, 514) | 205.6 (205.6, 226.3, 198.5) | 213.3 (213.3, 205.7, 245.7) | 0.36 |  | 1.04 |  |
| memory: copy 64 bytes, ns | 83.53 (83.53, 80.64, 88.84) | 28.05 (28.05, 35.22, 26.75) | 26.32 (26.32, 25.79, 32.92) | 0.34 |  | 0.94 |  |
| memory: set 32 MiB, a KiB, ns | 194.8 (197.8, 194.8, 163.8) | 115.2 (115.2, 126.2, 99.49) | 100 (94.97, 100, 110.2) | 0.59 |  | 0.87 |  |
| memory: strlen and strchr of 1 KiB, ns | 5234 (7991, 5206, 5234) | 2332 (2332, 3449, 2324) | 2358 (2238, 2358, 3099) | 0.45 |  | 1.01 |  |
| kernel: clock_gettime, ns | 140.3 (140.3, 142.4, 120.6) | 90.84 (104, 90.84, 79.46) | 81.63 (81.72, 81.63, 64.8) | 0.65 |  | 0.90 |  |
| kernel: a byte through a pipe to a process and back, ns | 7.115e+05 (7.115e+05, 1.563e+06, 2.65e+05) | 1.543e+05 (1.543e+05, 2.729e+05, 1.532e+05) | 1.854e+05 (1.854e+05, 1.708e+05, 1.88e+05) | 0.22 |  | 1.20 |  |
| kernel: mprotect twice, ns | 4.109e+04 (4.229e+04, 4.109e+04, 2.433e+04) | 1.598e+04 (1.669e+04, 1.598e+04, 1.164e+04) | 1.142e+04 (1.142e+04, 1.112e+04, 1.598e+04) | 0.39 |  | 0.71 |  |
| kernel: fork and exit, ns | 2.656e+07 (3.273e+07, 2.656e+07, 2.495e+07) | 1.302e+07 (1.277e+07, 1.302e+07, 2.052e+07) | 1.724e+07 (2.049e+07, 1.724e+07, 1.377e+07) | 0.49 |  | 1.32 |  |
| threads: an atomic add, alone, ns | 17.89 (21.06, 17.89, 14.05) | 7.526 (7.526, 8.602, 7.307) | 7.407 (7.314, 7.407, 7.577) | 0.42 |  | 0.98 |  |
| threads: an atomic add, 4 at once, ns | 141.2 (142, 106.7, 141.2) | 63.65 (63.91, 63.65, 61.9) | 61.7 (59.92, 61.7, 68.63) | 0.45 |  | 0.97 |  |
| threads: a mutex, 4 at once, ns | 1073 (1590, 1073, 969.3) | 494.7 (494.7, 553.7, 424.3) | 406.1 (379.7, 406.1, 545) | 0.46 |  | 0.82 |  |
| memory: a random load in 256 KiB, ns | 16.83 (24.44, 16.83, 15.22) | 19.42 (19.6, 19.42, 14.32) | 14.8 (13.76, 14.8, 18.63) | 1.15 |  | 0.76 |  |
| memory: a random load in 4 MiB, ns | 114.3 (134.5, 114.3, 91.98) | 121.8 (121.8, 130.2, 106.2) | 103.7 (99.71, 103.7, 124.3) | 1.07 |  | 0.85 |  |
| new code: dlopen, ms | 8.043 (8.043, 8.179, 3.204) | 4.117 (4.117, 5.261, 2.377) | 2.568 (2.394, 2.568, 4.394) | 0.51 |  | 0.62 |  |
| new code: second run, ns | 1558 (5045, 1558, 922.2) | 1.763e+04 (1.763e+04, 1.791e+04, 1.335e+04) | 1.134e+04 (1.103e+04, 1.134e+04, 1.466e+04) | 11.32 |  | 0.64 |  |
| new code: later runs, ns | 1265 (1496, 1265, 950.4) | 987.1 (987.1, 1076, 752.4) | 741.6 (703.4, 741.6, 1012) | 0.78 |  | 0.75 |  |
| java: hash maps and strings, first pass, ms | 92.06 (101.8, 92.06, 90.88) | 138.3 (200.8, 138.3, 94.42) | 90.66 (90.66, 83.25, 155.1) | 1.50 |  | 0.66 |  |
| java: sorting strings, first pass, ms | 62.29 (62.29, 58.58, 82.79) | 49.14 (75.02, 49.14, 35.35) | 58.47 (58.47, 40.08, 62.54) | 0.79 |  | 1.19 |  |
| java: sorting strings, later passes, ms | 67.89 (67.89, 75.22, 58.33) | 48.45 (57.59, 48.45, 34.51) | 33.17 (33.17, 30.71, 56.85) | 0.71 |  | 0.68 |  |
| java: allocating trees, first pass, ms | 41.45 (44.15, 41.45, 35.39) | 47.97 (47.97, 53.73, 30.99) | 32.18 (31.69, 32.18, 61.04) | 1.16 |  | 0.67 |  |
| java: allocating trees, later passes, ms | 15.22 (14.63, 17.3, 15.22) | 16.86 (17.87, 16.86, 10.22) | 12.53 (9.521, 12.53, 18.66) | 1.11 |  | 0.74 |  |
| adb install of a 4 MB app, s | 2.205 (2.205, 2.928, 1.888) | 1.986 (2.188, 1.986, 1.179) | 1.322 (1.285, 1.322, 2.358) | 0.90 |  | 0.67 |  |
| dex2oat: an app with 11 MB of dex (debuggable, so ART only verifies it), s | 6.041 (5.566, 7.785, 6.041) | 5.293 (5.293, 6.044, 3.761) | 3.748 (3.748, 3.698, 6.252) | 0.88 |  | 0.71 |  |
| the guest's clock against the host's, % | 99.95 (99.92, 99.95, 99.96) | 99.96 (99.94, 99.96, 100.1) | 99.94 (99.92, 99.94, 99.97) | 1.00 |  | 1.00 |  |
| the host's own other guests took, s of CPU | 21.76 (29.49, 21.76, 2.71) | 18.18 (36.53, 18.18, 15.07) | 6.48 (6.48, 4.91, 26.21) | 0.84 |  | 0.36 |  |
| to stop, s | 10.5 (10.5, 10.4, 10.5) | 0.168 (0.2176, 0.1672, 0.168) | 0.1691 (0.1691, 0.1176, 0.2186) | 0.02 |  | 1.01 |  |
| all vCPUs' counters at the end of oft-1: blocks, thousands | none | 9163 (9163) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-1: lookups, thousands | none | 6.765e+04 (6.765e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-1: entries, thousands | none | 1.275e+05 (1.275e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-1: blocks, thousands | none | none | 9110 (9110) |  |  |  |  |
| all vCPUs' counters at the end of ies-1: copied, thousands | none | none | 4346 (4346) |  |  |  |  |
| all vCPUs' counters at the end of ies-1: lookups, thousands | none | none | 6.17e+04 (6.17e+04) |  |  |  |  |
| all vCPUs' counters at the end of ies-1: entries, thousands | none | none | 1.211e+05 (1.211e+05) |  |  |  |  |
| all vCPUs' counters at the end of oft-2: blocks, thousands | none | 9185 (9185) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-2: lookups, thousands | none | 6.476e+04 (6.476e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-2: entries, thousands | none | 1.238e+05 (1.238e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-2: blocks, thousands | none | none | 9176 (9176) |  |  |  |  |
| all vCPUs' counters at the end of ies-2: copied, thousands | none | none | 4342 (4342) |  |  |  |  |
| all vCPUs' counters at the end of ies-2: lookups, thousands | none | none | 6.201e+04 (6.201e+04) |  |  |  |  |
| all vCPUs' counters at the end of ies-2: entries, thousands | none | none | 1.226e+05 (1.226e+05) |  |  |  |  |
| all vCPUs' counters at the end of ies-3: blocks, thousands | none | none | 9208 (9208) |  |  |  |  |
| all vCPUs' counters at the end of ies-3: copied, thousands | none | none | 4352 (4352) |  |  |  |  |
| all vCPUs' counters at the end of ies-3: lookups, thousands | none | none | 6.595e+04 (6.595e+04) |  |  |  |  |
| all vCPUs' counters at the end of ies-3: entries, thousands | none | none | 1.259e+05 (1.259e+05) |  |  |  |  |
| all vCPUs' counters at the end of oft-3: blocks, thousands | none | 9185 (9185) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-3: lookups, thousands | none | 6.647e+04 (6.647e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-3: entries, thousands | none | 1.271e+05 (1.271e+05) | none |  |  |  |  |


**Host: renderer**

- qemu: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x3)
- soft: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x3)
- soft-copies: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x3)

**The guest's CPU, as emu says**

- qemu: emu: software mode: QEMU 11.1 at /workspaces/x86-hive/sdk/simee/qemu/simee-2026.12.24.1/bin/qemu-system-x86_64, guest CPU on TCG (-accel off); /dev/kvm: No such file or directory, 0 KVM files held (x3)
- soft: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x3)
- soft-copies: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x3)

**Guest: clock source**

- qemu: tsc (x3)
- soft: tsc (x3)
- soft-copies: tsc (x3)

**Guest: ro.hw_timeout_multiplier**

- qemu: 10 (x3)
- soft: 10 (x3)
- soft-copies: 10 (x3)

**Guest: CPU flags**

- qemu: fpu de pse tsc msr pae mce cx8 apic sep mtrr pge mca cmov pat pse36 clflush acpi mmx fxsr sse sse2 ss ht syscall nx mmxext pdpe1gb rdtscp lm 3dnowext 3dnow nopl cpuid pni pclmulqdq monitor ssse3 fma cx16 pcid sse4_1 sse4_2 x2apic movbe popcnt aes xsave avx f16c rdrand hypervisor lahf_lm cmp_legacy svm cr8_legacy abm sse4a 3dnowprefetch vmmcall fsgsbase bmi1 avx2 smep bmi2 mpx rdseed adx smap clflushopt clwb sha_ni xsaveopt xgetbv1 xsaveerptr wbnoinvd arat npt vgif umip pku ospke vaes rdpid (x3)
- soft: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 ht syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x3)
- soft-copies: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 ht syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x3)

**Guest: CPUs, memory**

- qemu: 4 MemTotal:        2019380 kB (x3)
- soft: 4 MemTotal:        2019572 kB; 4 MemTotal:        2019568 kB (x2)
- soft-copies: 4 MemTotal:        2019572 kB; 4 MemTotal:        2019568 kB; 4 MemTotal:        2019576 kB

**the load's clock against the host's**

- qemu: 0.97 (x2); 0.96
- soft: 0.98; 0.97 (x2)
- soft-copies: 0.98 (x2); 0.96

**emu's trouble**

- qemu: emu: /workspaces/x86-hive/sdk/simee/qemu/simee-#.12.24.1/bin/qemu-system-x86_64 -nodefaults -no-user-config -display none -M pc,memory-backend=mem -accel tcg,th (x3); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-as.sock","type":"unix"},"x-no-posted-writes":true}: war (x3); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-pipe.sock","type":"unix"},"x-no-posted-writes":true,"ad (x3); emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x3)
- soft: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x3)
- soft-copies: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x3)

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28 copies = 8e9917b36b86864af40f7126645dbec59caa2483

**The host**: 9 boots, all behind the quiet gate, 9 of them after a wait; most steal in one: 3.42 % of the CPU time (work-soft-1). Each boot is in boots.tsv.

**What didn't work**

- round 1, qemu, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 1, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 1, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 2, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 2, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 2, qemu, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 3, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 3, qemu, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 3, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 

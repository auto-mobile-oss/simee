## work, 5 of 5 rounds, on Intel(R) Xeon(R) Processor @ 2.20GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | qemu | soft | soft / qemu |  |
|---|---|---|---|---|
| adb shell echo, ms | 166.7 (156.7, 152.1, 181, 175.9, 166.7) | 161.9 (163.1, 159.3, 172.4, 161.9, 161.5) | 0.97 | too noisy |
| adb shell pm list packages, ms | 469.6 (451.2, 453.2, 574.1, 510.2, 469.6) | 538.3 (551.2, 512.1, 586.5, 530.8, 538.3) | 1.15 | too noisy |
| adb push, MiB/s | 43.11 (47.77, 42.74, 34.92, 44.03, 43.11) | 75.15 (75.15, 94, 69.82, 73.26, 79.72) | 1.74 | **better** |
| adb pull, MiB/s | 52 (51.5, 53.3, 39.47, 57.17, 52) | 78.19 (75.37, 76.78, 98.11, 96.97, 78.19) | 1.50 | too noisy |
| adb install of a 39 MB app, s | 2.696 (2.981, 2.302, 2.629, 2.696, 2.712) | 1.932 (1.805, 1.899, 1.998, 2.117, 1.932) | 0.72 | **better** |
| dex2oat: the launcher to `speed`, s | 21.34 (21.34, 20.76, 23.81, 21.69, 20.53) | 16.53 (16.78, 15.71, 16.53, 16.93, 15.7) | 0.77 | **better** |
| a shell loop of 100,000, ms | 6800 (6800, 8541, 7268, 6703, 6392) | 3043 (3091, 3043, 3420, 2976, 3035) | 0.45 | **better** |
| 4 md5 of 64 MiB at once, ms | 1217 (1262, 1168, 1220, 1217, 1124) | 1240 (1160, 1240, 1307, 1255, 1182) | 1.02 | level or not shown |
| integer: a bytecode interpreter's step, ns | 14.81 (14.81, 14.88, 15.29, 14.76, 14.71) | 102 (94.87, 102, 102.5, 106.5, 98.29) | 6.89 | **worse** |
| integer: a SHA-256 round in C, ns | 8.813 (8.813, 8.733, 9.378, 8.857, 8.463) | 6.938 (6.703, 6.844, 6.963, 7.068, 6.938) | 0.79 | **better** |
| floating point: SSE matrix product, a multiply-add, ns | 12.91 (13.07, 13.05, 12.86, 12.91, 12.65) | 0.566 (0.555, 0.547, 0.566, 0.584, 0.578) | 0.04 | **better** |
| floating point: libm's sin, exp and pow, ns | 1314 (1309, 1498, 1327, 1314, 1292) | 148.2 (158, 144, 149.3, 148.2, 142.6) | 0.11 | **better** |
| memory: a random load in 64 MiB, ns | 158.5 (150.7, 158.5, 157, 234.9, 161.4) | 240 (239, 233.3, 254.2, 262.6, 240) | 1.51 | level or not shown |
| kernel: a system call, ns | 631.7 (623.2, 692.4, 666.2, 631.7, 622.1) | 405.8 (420.6, 392.4, 401.6, 422.2, 405.8) | 0.64 | **better** |
| kernel: a page fault, new page, ns | 2.077e+04 (2.077e+04, 2.254e+04, 1.401e+04, 1.634e+04, 2.179e+04) | 1.101e+04 (9423, 9809, 1.139e+04, 1.104e+04, 1.101e+04) | 0.53 | too noisy |
| kernel: fork and exec of true, ns | 1.447e+08 (1.656e+08, 1.426e+08, 1.886e+08, 1.447e+08, 1.321e+08) | 1.609e+08 (1.778e+08, 1.39e+08, 1.609e+08, 1.312e+08, 1.695e+08) | 1.11 | too noisy |
| new code: first run, a function, ns | 1423 (1080, 1423, 1095, 1469, 1501) | 3.189e+04 (2.841e+04, 2.921e+04, 3.285e+04, 3.189e+04, 3.666e+04) | 22.41 | too noisy |
| java: arithmetic on arrays, first pass, ms | 70.86 (69.95, 71.56, 71.25, 70.86, 70.43) | 55.27 (62.64, 55.27, 81.47, 51.01, 51.53) | 0.78 | too noisy |
| java: arithmetic on arrays, later passes, ms | 28.91 (29.31, 28.91, 31.53, 28.46, 27.94) | 6.944 (6.275, 6.944, 7.397, 7.362, 6.811) | 0.24 | **better** |
| java: hash maps and strings, later passes, ms | 30.95 (33.18, 28.55, 30.79, 31.73, 30.95) | 26.08 (21.88, 26.39, 26.08, 30.54, 24.16) | 0.84 | level or not shown |
| *Only to explain:* | | | | |
| from a completed boot until it uses less than a core, s | 75.64 (70.57, 80.68, 75.64, 70.58, 80.65) | 45.46 (45.46, 50.41, 50.39, 45.37, 45.4) | 0.60 |  |
| adb shell getprop, ms | 243.5 (216.2, 227.2, 260.8, 243.5, 246.9) | 275.1 (287.4, 259.4, 275.1, 288.3, 272.4) | 1.13 |  |
| adb shell am start, ms | 504.5 (409.9, 479.7, 515.6, 532.4, 504.5) | 682.8 (743.4, 636.6, 851.8, 568.2, 682.8) | 1.35 |  |
| adb shell dumpsys activity, ms | 318.4 (304, 301.9, 369.6, 318.4, 321) | 370.9 (400.8, 335.4, 370.9, 457.3, 334.1) | 1.17 |  |
| integer: xorshift and multiply, ns | 2.896 (2.844, 2.896, 2.82, 3.058, 2.957) | 2.2 (2.138, 2.196, 2.432, 2.2, 2.265) | 0.76 |  |
| integer: the same on 4 threads, ns | 3.326 (3.208, 3.239, 3.326, 3.491, 3.627) | 2.445 (2.355, 2.368, 2.602, 2.559, 2.445) | 0.74 |  |
| integer: 64 bit division, ns | 15.94 (16.22, 15.66, 15.69, 24.23, 15.94) | 10.46 (9.743, 10.27, 10.46, 10.5, 10.64) | 0.66 |  |
| integer: quicksort, an element, ns | 222.3 (223.5, 221.4, 218.9, 226.6, 222.3) | 181.8 (171.8, 185.1, 180.3, 187, 181.8) | 0.82 |  |
| integer: libc's qsort, an element, ns | 683.2 (814.1, 684.6, 668.6, 683.2, 670.3) | 565.1 (553.7, 577.9, 565.1, 584.2, 550.4) | 0.83 |  |
| integer: a call and return, ns | 9.719 (9.95, 9.719, 9.625, 10.08, 9.488) | 7.453 (6.468, 7.453, 7.788, 7.027, 7.652) | 0.77 |  |
| integer: a call through a table, ns | 17.07 (17.48, 16.8, 17, 17.07, 17.36) | 12.46 (12.05, 12.87, 12.46, 13.38, 11.35) | 0.73 |  |
| integer: a bytecode step, operations 32 bytes apart, ns | 9.764 (10.08, 10.09, 9.669, 9.764, 9.505) | 7.001 (6.828, 7.001, 7.047, 7.089, 6.931) | 0.72 |  |
| strings: repe cmpsw of 16 characters, ns | 128.8 (73.86, 134.1, 128.8, 137.4, 128.4) | 45.32 (44.34, 44.18, 45.32, 45.89, 45.33) | 0.35 |  |
| strings: the same in a loop, ns | 270.8 (216.3, 289.8, 270.8, 284.8, 266.3) | 120.8 (123.7, 118.8, 119.7, 123.9, 120.8) | 0.45 |  |
| floating point: scalar, a step of an orbit, ns | 124.9 (122.4, 124.9, 123, 126.6, 126.7) | 21.81 (21.11, 21.55, 22.05, 21.88, 21.81) | 0.17 |  |
| floating point: the same on 4 threads, ns | 15.67 (14.48, 15.29, 16.4, 15.75, 15.67) | 0.744 (0.981, 0.735, 0.739, 0.744, 0.747) | 0.05 |  |
| memory: copy 32 MiB, a KiB, ns | 639.9 (626.1, 642.8, 639.9, 641.8, 634.4) | 518.2 (494.4, 504, 519.4, 566.5, 518.2) | 0.81 |  |
| memory: copy 4 KiB, a KiB, ns | 589.5 (580, 594.6, 592.3, 589.5, 577.1) | 274.7 (267.4, 273.6, 274.7, 279.2, 275.7) | 0.47 |  |
| memory: copy 64 bytes, ns | 65.7 (62.35, 99.66, 65.3, 65.7, 102.8) | 35.03 (34.67, 32.85, 35.78, 35.56, 35.03) | 0.53 |  |
| memory: set 32 MiB, a KiB, ns | 168.3 (166.6, 171.2, 165.8, 172.6, 168.3) | 185.8 (181, 183.8, 191.1, 195.1, 185.8) | 1.10 |  |
| memory: strlen and strchr of 1 KiB, ns | 6093 (6003, 6111, 6829, 6093, 5894) | 3089 (3263, 3034, 3089, 3196, 3068) | 0.51 |  |
| kernel: clock_gettime, ns | 104.6 (104.2, 104.6, 107.5, 106.4, 103.5) | 107.4 (106.9, 110.2, 107.2, 118.3, 107.4) | 1.03 |  |
| kernel: a byte through a pipe to a process and back, ns | 7.054e+05 (6.202e+05, 1.255e+06, 5.187e+05, 7.385e+05, 7.054e+05) | 2.989e+05 (2.416e+05, 2.989e+05, 3.307e+05, 2.411e+05, 3.175e+05) | 0.42 |  |
| kernel: mprotect twice, ns | 2.055e+04 (2.146e+04, 1.707e+04, 2.055e+04, 2.454e+04, 1.662e+04) | 1.026e+04 (1.024e+04, 9719, 1.305e+04, 1.251e+04, 1.026e+04) | 0.50 |  |
| kernel: fork and exit, ns | 4.383e+07 (4.383e+07, 4.414e+07, 4.049e+07, 4.554e+07, 4.189e+07) | 2.265e+07 (2.227e+07, 2.265e+07, 2.366e+07, 2.488e+07, 2.265e+07) | 0.52 |  |
| threads: an atomic add, alone, ns | 17.49 (17.49, 17.16, 17.88, 17.41, 17.58) | 8.556 (8.402, 8.469, 8.69, 8.556, 8.69) | 0.49 |  |
| threads: an atomic add, 4 at once, ns | 150.6 (150.6, 141.6, 153.6, 137.3, 154.2) | 77.62 (77.62, 77.61, 76.69, 85.64, 89.54) | 0.52 |  |
| threads: a mutex, 4 at once, ns | 865.3 (870.8, 865.3, 880.6, 841.6, 832.9) | 530.8 (515.5, 530.8, 541.6, 558.9, 528.2) | 0.61 |  |
| memory: a random load in 256 KiB, ns | 9.59 (9.853, 9.59, 9.706, 9.477, 9.534) | 9.775 (9.775, 9.544, 10.05, 10.51, 9.696) | 1.02 |  |
| memory: a random load in 4 MiB, ns | 34.64 (32.19, 36.56, 63.07, 34.41, 34.64) | 44.9 (43.47, 43.68, 118.4, 116.4, 44.9) | 1.30 |  |
| new code: dlopen, ms | 3.457 (3.543, 3.242, 3.457, 3.748, 3.443) | 1.838 (1.838, 1.676, 2.408, 1.812, 2.144) | 0.53 |  |
| new code: second run, ns | 1042 (1199, 885.2, 1042, 1053, 904.6) | 1.705e+04 (1.705e+04, 1.718e+04, 1.527e+04, 1.82e+04, 1.704e+04) | 16.37 |  |
| new code: later runs, ns | 893.8 (988.2, 893.8, 833.1, 909.6, 868.7) | 630.9 (493.4, 540.5, 774.9, 658.9, 630.9) | 0.71 |  |
| java: hash maps and strings, first pass, ms | 82.92 (82.92, 131.8, 80.04, 88.97, 81.24) | 86.8 (85.74, 84.28, 92.45, 86.83, 86.8) | 1.05 |  |
| java: sorting strings, first pass, ms | 49.17 (49.17, 57.58, 47.15, 52.44, 43.65) | 42.87 (37.71, 41.53, 87.32, 42.87, 45.28) | 0.87 |  |
| java: sorting strings, later passes, ms | 51.47 (52.13, 51.47, 39.64, 49.23, 53.08) | 36.28 (36.28, 35.1, 41.31, 41.05, 34.13) | 0.70 |  |
| java: allocating trees, first pass, ms | 39.27 (39.27, 40.91, 37.96, 40.57, 37.76) | 35.58 (33.13, 35.58, 35.6, 37.74, 33.61) | 0.91 |  |
| java: allocating trees, later passes, ms | 11.54 (11.58, 13.11, 11.54, 11.44, 11.12) | 8.691 (7.206, 8.059, 8.824, 8.691, 8.697) | 0.75 |  |
| adb install of a 4 MB app, s | 1.79 (2.151, 1.85, 1.79, 1.506, 1.569) | 1.215 (1.06, 1.215, 1.553, 1.355, 1.21) | 0.68 |  |
| dex2oat: an app with 11 MB of dex (debuggable, so ART only verifies it), s | 4.84 (5.646, 4.492, 5.401, 4.84, 4.636) | 4.011 (3.805, 4.011, 4.195, 4.151, 3.837) | 0.83 |  |
| the guest's clock against the host's, % | 99.86 (99.91, 99.82, 99.93, 99.78, 99.86) | 99.99 (99.99, 99.99, 100, 100.1, 99.94) | 1.00 |  |
| the host's own other guests took, s of CPU | 0.08 (0.08, 0.07, 0.1, 0.08, 0.06) | 0.06 (0.07, 0.04, 0.06, 0.06, 0.07) | 0.75 |  |
| to stop, s | 10.62 (10.62, 10.67, 10.67, 10.61, 10.57) | 0.3336 (0.3336, 0.482, 0.2832, 0.3246, 0.375) | 0.03 |  |
| all vCPUs' counters at the end of oft-1: blocks, thousands | none | 9107 (9107) |  |  |
| all vCPUs' counters at the end of oft-1: lookups, thousands | none | 6.533e+04 (6.533e+04) |  |  |
| all vCPUs' counters at the end of oft-1: entries, thousands | none | 1.249e+05 (1.249e+05) |  |  |
| all vCPUs' counters at the end of oft-2: blocks, thousands | none | 9121 (9121) |  |  |
| all vCPUs' counters at the end of oft-2: lookups, thousands | none | 5.922e+04 (5.922e+04) |  |  |
| all vCPUs' counters at the end of oft-2: entries, thousands | none | 1.189e+05 (1.189e+05) |  |  |
| all vCPUs' counters at the end of oft-3: blocks, thousands | none | 9151 (9151) |  |  |
| all vCPUs' counters at the end of oft-3: lookups, thousands | none | 6.033e+04 (6.033e+04) |  |  |
| all vCPUs' counters at the end of oft-3: entries, thousands | none | 1.203e+05 (1.203e+05) |  |  |
| all vCPUs' counters at the end of oft-4: blocks, thousands | none | 9162 (9162) |  |  |
| all vCPUs' counters at the end of oft-4: lookups, thousands | none | 5.968e+04 (5.968e+04) |  |  |
| all vCPUs' counters at the end of oft-4: entries, thousands | none | 1.197e+05 (1.197e+05) |  |  |
| all vCPUs' counters at the end of oft-5: blocks, thousands | none | 9122 (9122) |  |  |
| all vCPUs' counters at the end of oft-5: lookups, thousands | none | 6.097e+04 (6.097e+04) |  |  |
| all vCPUs' counters at the end of oft-5: entries, thousands | none | 1.197e+05 (1.197e+05) |  |  |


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

- qemu: 4 MemTotal:        2019380 kB (x5)
- soft: 4 MemTotal:        2019572 kB (x3); 4 MemTotal:        2019568 kB; 4 MemTotal:        2019564 kB

**Guest: renderer**

- qemu: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)
- soft: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)

**the load's clock against the host's**

- qemu: 0.97 (x3); 0.96; 0.98
- soft: 0.98 (x2); 0.97 (x3)

**emu's trouble**

- qemu: emu: /workspaces/x86-hive/sdk/simee/qemu/simee-#.12.24.1/bin/qemu-system-x86_64 -nodefaults -no-user-config -display none -M pc,memory-backend=mem -accel tcg,th (x5); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-as.sock","type":"unix"},"x-no-posted-writes":true}: war (x5); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-pipe.sock","type":"unix"},"x-no-posted-writes":true,"ad (x5); emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x5)
- soft: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x5)

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28

**The host**: 10 boots, all behind the quiet gate, 9 of them after a wait; most steal in one: 0.01 % of the CPU time (work-soft-1). Each boot is in boots.tsv.

**Thrown away for steal**, over 1.0 % in a boot (cells, not boots): qemu 0, soft 0


**What didn't work**

- nothing

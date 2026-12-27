## transfers, 8 of 8 rounds, on Intel(R) Xeon(R) Processor @ 3.60GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | soft-main | soft-copies | soft-again | soft-copies / soft-main |  | soft-again / soft-main |  |
|---|---|---|---|---|---|---|---|
| adb push, MiB/s, median of 40 in a boot | 67.55 (74.24, 52.92, 74.05, 70.67, 64.43, 61.56, 42.67, 77.45) | 74.75 (72.87, 75.7, 68.3, 68.48, 79.21, 73.81, 77.09, 82.15) | 71.27 (51.92, 70.73, 56.29, 78.09, 71.81, 66.27, 73.97, 82.64) | 1.11 | too noisy | 1.06 | too noisy |
| adb pull, MiB/s, median of 40 in a boot | 105.6 (109.9, 94.13, 119.1, 104.8, 105.4, 121.3, 105.7, 104.4) | 110.3 (126.9, 113.6, 118.3, 107.1, 98.28, 118.7, 95.36, 101.6) | 106.8 (85.95, 102.4, 119.7, 106.7, 106.9, 107.7, 112.7, 103.9) | 1.05 | too noisy | 1.01 | level or not shown |
| *Only to explain:* | | | | | | | |
| from a completed boot until it uses less than a core, s | 120.9 (135.8, 120.9, 110.7, 100.7, 120.9, 125.8, 130.8, 100.8) | 118.4 (135.7, 135.9, 120.8, 115.9, 115.9, 150.8, 105.8, 110.8) | 130.8 (145.8, 160.8, 130.8, 125.9, 130.8, 135.8, 115.8, 100.8) | 0.98 |  | 1.08 |  |
| 40 of adb push: seconds | 39.05 (35.38, 50.59, 35.28, 36.29, 41.81, 46.61, 58.22, 33.56) | 35.6 (36.37, 34.84, 38.61, 37.93, 33.48, 36.9, 33.73, 32.21) | 39.17 (53.44, 42.76, 50.02, 34.16, 36.7, 41.63, 35.99, 32.04) | 0.91 |  | 1.00 |  |
| 40 of adb push: the host's other guests took, s | 0.06 (0.04, 5.19, 0.01, 0.04, 0.07, 0.32, 0.92, 0.05) | 0.045 (0.03, 0.02, 0.02, 0.06, 0.04, 0.06, 0.05, 0.05) | 0.14 (0.76, 0.44, 0.8, 0.05, 0.04, 0.23, 0.04, 0.03) | 0.75 |  | 2.33 |  |
| 40 of adb push: the vCPU's thread, user, s | 38.7 (35.09, 50.2, 35.02, 35.98, 41.41, 45.96, 57.86, 33.12) | 35.05 (36.15, 33.95, 38.36, 37.55, 32.33, 36.55, 33.39, 31.8) | 38.7 (53.11, 42.38, 49.73, 33.79, 36.43, 40.97, 35.56, 31.67) | 0.91 |  | 1.00 |  |
| 40 of adb push: the vCPU's thread, system, s | 0.215 (0.13, 0.2, 0.15, 0.14, 0.23, 0.56, 0.26, 0.26) | 0.215 (0.13, 0.76, 0.14, 0.2, 0.96, 0.23, 0.17, 0.24) | 0.22 (0.23, 0.25, 0.18, 0.21, 0.18, 0.56, 0.27, 0.19) | 1.00 |  | 1.02 |  |
| 40 of adb push: all other threads, s | 4.31 (4.24, 4.38, 3.87, 4.44, 4.53, 3.35, 3.67, 4.63) | 4.14 (3.09, 3.69, 3.82, 4.63, 4.66, 3.75, 4.66, 4.46) | 3.92 (3.69, 4.08, 3.45, 4.4, 3.76, 3.67, 4.64, 4.41) | 0.96 |  | 0.91 |  |
| 40 of adb push: the vCPU's thread waited for a CPU, s | 0.002042 (0.002236, 0.003091, 0.001541, 0.002313, 0.002033, 0.001463, 0.001717, 0.00205) | 0.002264 (0.001402, 0.002238, 0.001382, 0.002629, 0.00184, 0.002462, 0.002289, 0.003836) | 0.00235 (0.002716, 0.002435, 0.002565, 0.001513, 0.002359, 0.002084, 0.001797, 0.002341) | 1.11 |  | 1.15 |  |
| 40 of adb pull: seconds | 24.26 (22.72, 28.26, 21.7, 24.22, 24.62, 22.34, 25.62, 24.31) | 23.56 (21.32, 23.21, 21.79, 23.92, 25.93, 21.82, 26.67, 25.33) | 24.36 (36.61, 25.21, 21.46, 24.57, 24.06, 24.15, 22.94, 25.13) | 0.97 |  | 1.00 |  |
| 40 of adb pull: the host's other guests took, s | 0.055 (0.04, 1.44, 0.02, 0.04, 0.06, 0.06, 0.14, 0.05) | 0.04 (0.03, 0.04, 0.02, 0.04, 0.07, 0.04, 0.06, 0.06) | 0.05 (2, 0.05, 0.03, 0.04, 0.05, 0.06, 0.04, 0.05) | 0.73 |  | 0.91 |  |
| 40 of adb pull: the vCPU's thread, user, s | 22.66 (21.41, 27.17, 20.69, 22.81, 23.65, 21.47, 24.78, 22.5) | 22.38 (20.52, 22.27, 20.7, 22.49, 24.44, 20.94, 24.93, 23.5) | 23.08 (35.22, 23.55, 20.52, 23.4, 22.48, 22.8, 21.52, 23.37) | 0.99 |  | 1.02 |  |
| 40 of adb pull: the vCPU's thread, system, s | 0.32 (0.4, 0.34, 0.28, 0.28, 0.29, 0.32, 0.32, 0.45) | 0.32 (0.27, 0.3, 0.32, 0.32, 0.34, 0.26, 0.42, 0.42) | 0.365 (0.44, 0.41, 0.28, 0.37, 0.35, 0.28, 0.36, 0.42) | 1.00 |  | 1.14 |  |
| 40 of adb pull: all other threads, s | 3.11 (3.21, 3.13, 3.04, 3.65, 3.09, 2.53, 2.91, 4.03) | 3.46 (2.63, 2.96, 3.19, 3.73, 3.89, 2.81, 4.28, 4.03) | 3.545 (3.46, 4.02, 2.88, 3.37, 3.76, 3.44, 3.63, 4.09) | 1.11 |  | 1.14 |  |
| 40 of adb pull: the vCPU's thread waited for a CPU, s | 0.003798 (0.01346, 0.00404, 0.003555, 0.005465, 0.002744, 0.001723, 0.001599, 0.006014) | 0.004461 (0.002184, 0.004256, 0.004665, 0.004748, 0.0056, 0.002676, 0.0056, 0.003894) | 0.004446 (0.01549, 0.005577, 0.002881, 0.003272, 0.004692, 0.003759, 0.004201, 0.005489) | 1.17 |  | 1.17 |  |
| the guest's clock against the host's, % | 99.87 (99.74, 99.94, 99.71, 99.91, 99.87, 100.3, 99.82, 99.87) | 99.93 (99.98, 99.96, 99.9, 99.95, 99.89, 99.88, 99.92, 100.1) | 99.84 (99.82, 99.66, 99.9, 99.85, 99.85, 100.1, 99.84, 99.71) | 1.00 |  | 1.00 |  |
| the host's own other guests took, s of CPU | 0.51 (2.1, 7.67, 0.42, 0.24, 0.36, 0.6, 1.45, 0.27) | 0.39 (0.29, 3.44, 0.21, 0.3, 0.41, 1.87, 1.38, 0.37) | 0.915 (3.38, 1.42, 1.41, 0.41, 0.52, 1.31, 0.26, 0.28) | 0.76 |  | 1.79 |  |
| to stop, s | 0.1421 (0.168, 0.1168, 0.167, 0.2678, 0.1171, 0.1168, 0.1167, 0.2702) | 0.1176 (0.1167, 0.1171, 0.118, 0.1194, 0.1172, 0.1167, 0.1217, 0.1696) | 0.2187 (0.3691, 0.1189, 0.1671, 0.1172, 0.2698, 0.1692, 0.2698, 0.2682) | 0.83 |  | 1.54 |  |
| all vCPUs' counters at the end of ain-1: blocks, thousands | 6146 (6146) | none | 6180 (6180) |  |  | 1.01 |  |
| all vCPUs' counters at the end of ain-1: lookups, thousands | 5.644e+04 (5.644e+04) | none | 5.64e+04 (5.64e+04) |  |  | 1.00 |  |
| all vCPUs' counters at the end of ain-1: entries, thousands | 1.233e+05 (1.233e+05) | none | 1.237e+05 (1.237e+05) |  |  | 1.00 |  |
| all vCPUs' counters at the end of ies-1: blocks, thousands | none | 6157 (6157) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-1: copied, thousands | none | 2457 (2457) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-1: lookups, thousands | none | 5.45e+04 (5.45e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-1: entries, thousands | none | 1.205e+05 (1.205e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-2: blocks, thousands | none | 6156 (6156) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-2: copied, thousands | none | 2458 (2458) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-2: lookups, thousands | none | 5.566e+04 (5.566e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-2: entries, thousands | none | 1.23e+05 (1.23e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ain-2: blocks, thousands | 6153 (6153) | none | 6148 (6148) |  |  | 1.00 |  |
| all vCPUs' counters at the end of ain-2: lookups, thousands | 5.351e+04 (5.351e+04) | none | 5.613e+04 (5.613e+04) |  |  | 1.05 |  |
| all vCPUs' counters at the end of ain-2: entries, thousands | 1.184e+05 (1.184e+05) | none | 1.24e+05 (1.24e+05) |  |  | 1.05 |  |
| all vCPUs' counters at the end of -try3: blocks, thousands | none | none | 6123 (6123) |  |  |  |  |
| all vCPUs' counters at the end of -try3: lookups, thousands | none | none | 5.492e+04 (5.492e+04) |  |  |  |  |
| all vCPUs' counters at the end of -try3: entries, thousands | none | none | 1.211e+05 (1.211e+05) |  |  |  |  |
| all vCPUs' counters at the end of -try2: blocks, thousands | 6160 (6160) | none | none |  |  |  |  |
| all vCPUs' counters at the end of -try2: lookups, thousands | 5.342e+04 (5.342e+04) | none | none |  |  |  |  |
| all vCPUs' counters at the end of -try2: entries, thousands | 1.176e+05 (1.176e+05) | none | none |  |  |  |  |
| all vCPUs' counters at the end of ies-3: blocks, thousands | none | 6147 (6147) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-3: copied, thousands | none | 2455 (2455) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-3: lookups, thousands | none | 5.479e+04 (5.479e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-3: entries, thousands | none | 1.211e+05 (1.211e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ain-4: blocks, thousands | 6153 (6153) | none | 6179 (6179) |  |  | 1.00 |  |
| all vCPUs' counters at the end of ain-4: lookups, thousands | 5.271e+04 (5.271e+04) | none | 5.321e+04 (5.321e+04) |  |  | 1.01 |  |
| all vCPUs' counters at the end of ain-4: entries, thousands | 1.157e+05 (1.157e+05) | none | 1.165e+05 (1.165e+05) |  |  | 1.01 |  |
| all vCPUs' counters at the end of ies-4: blocks, thousands | none | 6181 (6181) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-4: copied, thousands | none | 2470 (2470) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-4: lookups, thousands | none | 5.178e+04 (5.178e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-4: entries, thousands | none | 1.151e+05 (1.151e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-5: blocks, thousands | none | 6147 (6147) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-5: copied, thousands | none | 2461 (2461) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-5: lookups, thousands | none | 5.327e+04 (5.327e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-5: entries, thousands | none | 1.18e+05 (1.18e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ain-5: blocks, thousands | 6153 (6153) | none | 6142 (6142) |  |  | 1.00 |  |
| all vCPUs' counters at the end of ain-5: lookups, thousands | 5.324e+04 (5.324e+04) | none | 5.673e+04 (5.673e+04) |  |  | 1.07 |  |
| all vCPUs' counters at the end of ain-5: entries, thousands | 1.181e+05 (1.181e+05) | none | 1.226e+05 (1.226e+05) |  |  | 1.04 |  |
| all vCPUs' counters at the end of ain-6: blocks, thousands | 6161 (6161) | none | 6140 (6140) |  |  | 1.00 |  |
| all vCPUs' counters at the end of ain-6: lookups, thousands | 5.58e+04 (5.58e+04) | none | 5.754e+04 (5.754e+04) |  |  | 1.03 |  |
| all vCPUs' counters at the end of ain-6: entries, thousands | 1.215e+05 (1.215e+05) | none | 1.234e+05 (1.234e+05) |  |  | 1.02 |  |
| all vCPUs' counters at the end of ies-6: blocks, thousands | none | 6155 (6155) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-6: copied, thousands | none | 2451 (2451) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-6: lookups, thousands | none | 5.508e+04 (5.508e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-6: entries, thousands | none | 1.218e+05 (1.218e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ain-7: blocks, thousands | 6146 (6146) | none | 6147 (6147) |  |  | 1.00 |  |
| all vCPUs' counters at the end of ain-7: lookups, thousands | 5.522e+04 (5.522e+04) | none | 5.263e+04 (5.263e+04) |  |  | 0.95 |  |
| all vCPUs' counters at the end of ain-7: entries, thousands | 1.231e+05 (1.231e+05) | none | 1.161e+05 (1.161e+05) |  |  | 0.94 |  |
| all vCPUs' counters at the end of ies-7: blocks, thousands | none | 6098 (6098) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-7: copied, thousands | none | 2445 (2445) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-7: lookups, thousands | none | 5.578e+04 (5.578e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-7: entries, thousands | none | 1.214e+05 (1.214e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-8: blocks, thousands | none | 6135 (6135) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-8: copied, thousands | none | 2454 (2454) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-8: lookups, thousands | none | 5.501e+04 (5.501e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-8: entries, thousands | none | 1.183e+05 (1.183e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ain-8: blocks, thousands | 6186 (6186) | none | 6144 (6144) |  |  | 0.99 |  |
| all vCPUs' counters at the end of ain-8: lookups, thousands | 4.949e+04 (4.949e+04) | none | 5.121e+04 (5.121e+04) |  |  | 1.03 |  |
| all vCPUs' counters at the end of ain-8: entries, thousands | 1.104e+05 (1.104e+05) | none | 1.123e+05 (1.123e+05) |  |  | 1.02 |  |


**Host: renderer**

- soft-main: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x8)
- soft-copies: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x8)
- soft-again: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x8)

**The guest's CPU, as emu says**

- soft-main: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x8)
- soft-copies: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x8)
- soft-again: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x8)

**Guest: clock source**

- soft-main: tsc (x8)
- soft-copies: tsc (x8)
- soft-again: tsc (x8)

**Guest: ro.hw_timeout_multiplier**

- soft-main: 10 (x8)
- soft-copies: 10 (x8)
- soft-again: 10 (x8)

**Guest: CPU flags**

- soft-main: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x8)
- soft-copies: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x8)
- soft-again: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x8)

**Guest: CPUs, memory**

- soft-main: 1 MemTotal:        2020268 kB (x8)
- soft-copies: 1 MemTotal:        2020268 kB (x7); 1 MemTotal:        2020276 kB
- soft-again: 1 MemTotal:        2020268 kB (x5); 1 MemTotal:        2020276 kB (x2); 1 MemTotal:        2020264 kB

**Guest: renderer**

- soft-main: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x8)
- soft-copies: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x8)
- soft-again: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x8)

**emu's trouble**

- soft-main: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x8)
- soft-copies: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x8)
- soft-again: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x8)

**The disk of the second boots**

- all: made by one first boot of `soft-main` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: copies = 8e9917b36b86864af40f7126645dbec59caa2483 main = 4e7f11803dab7886ab4a7c044688aff9ee85abfd again = 4e7f11803dab7886ab4a7c044688aff9ee85abfd

**The host**: 24 boots, all behind the quiet gate, 2 of them after a wait; most steal in one: 0.50 % of the CPU time (transfers-soft-main-2). Each boot is in boots.tsv.

**The host's memory**: not the same all through, or too little, in transfers-soft-again-1 (16227 to 8035 MB, at least 3893 available); transfers-soft-again-3-try3 (3939 to 8035 MB, at least 647 available)

**Thrown away for steal**, over 1.0 % in a boot (cells, not boots): soft-main 1, soft-copies 0, soft-again 2

- round 3, soft-again, try 1: 1.94 %
- round 3, soft-again, try 2: 1.05 %
- round 3, soft-main, try 1: 1.45 %

**What didn't work**

- nothing

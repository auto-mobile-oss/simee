## ui, 5 of 5 rounds, on Intel(R) Xeon(R) Processor @ 2.20GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | qemu | soft | soft / qemu |  |
|---|---|---|---|---|
| launcher swipes, second run: frames a second | 15.81 (14.92, 15.96, 13.12, 16.15, 15.81) | 21.46 (22.04, 20.38, 20.96, 21.46, 23.27) | 1.36 | **better** |
| launcher swipes, second run: frame time p50, ms | 53 (61, 53, 73, 53, 53) | 31 (30, 34, 31, 32, 25) | 0.58 | too noisy |
| launcher swipes, second run: frame time p90, ms | 105 (113, 105, 121, 105, 101) | 69 (65, 77, 69, 69, 61) | 0.66 | **better** |
| launcher swipes, second run: janky frames, % | 62.17 (68.04, 62.17, 75.66, 60.95, 61.07) | 33.33 (27.75, 37.92, 33.39, 33.33, 24.3) | 0.54 | **better** |
| launcher swipes, second run: host CPU, cores | 1.902 (1.939, 1.902, 2.011, 1.886, 1.881) | 1.69 (1.657, 1.706, 1.69, 1.7, 1.587) | 0.89 | **better** |
| scrolling Settings, second run: frames a second | 23.15 (22.5, 24.54, 21.77, 23.15, 23.46) | 35.23 (35.46, 35.23, 34.5, 35.5, 35.19) | 1.52 | **better** |
| scrolling Settings, second run: frame time p50, ms | 53 (53, 48, 57, 53, 48) | 27 (27, 28, 29, 27, 25) | 0.51 | **better** |
| scrolling Settings, second run: janky frames, % | 65.61 (67.86, 59.72, 72.97, 65.61, 62.46) | 11.16 (10.63, 11.35, 15.72, 11.16, 11.15) | 0.17 | **better** |
| Settings, cold start, ms | 4300 (4322, 5125, 4211, 4300, 4209) | 3310 (3004, 3310, 3455, 3315, 2985) | 0.77 | **better** |
| the playground app (Compose), cold start, ms | 1.502e+04 (1.443e+04, 1.502e+04, 1.544e+04, 1.46e+04, 1.563e+04) | 1.025e+04 (9467, 1.025e+04, 1.041e+04, 1.035e+04, 9855) | 0.68 | **better** |
| the playground app (Compose), start from the background, ms | 504.5 (576.5, 499.5, 504.5, 408, 542.5) | 384.5 (384.5, 455.5, 409, 365.5, 355) | 0.76 | too noisy |
| tap to frame: tap -> first changed frame seen, median ms | 109.1 (108.6, 119, 109.1, 104.1, 109.5) | 71.82 (68.99, 71.82, 82.71, 82.14, 68.28) | 0.66 | too noisy |
| API: tap, then a screenshot, ms | 19.94 (19.25, 20.94, 19.37, 20.38, 19.94) | 22.21 (22.21, 22.58, 21.46, 20.76, 23.04) | 1.11 | level or not shown |
| API: observe, ms | 8046 (8195, 8006, 8606, 8046, 7609) | 7634 (7556, 7634, 8044, 7877, 7427) | 0.95 | level or not shown |
| *Only to explain:* | | | | |
| from a completed boot until it uses less than a core, s | 75.61 (75.61, 70.62, 80.73, 80.62, 75.55) | 45.39 (45.37, 45.39, 50.41, 55.41, 45.35) | 0.60 |  |
| API: tap, ms | 9.096 (9.024, 9.054, 9.153, 9.115, 9.096) | 9.027 (9.027, 8.923, 9.151, 9.13, 8.834) | 0.99 |  |
| API: screenshot to a file, ms | 12.05 (10.99, 10.86, 12.05, 12.19, 12.45) | 9.283 (9.283, 12.53, 7.963, 8.901, 9.931) | 0.77 |  |
| API: the first observe, which starts its reader, s | 10 (9.91, 9.739, 10, 10.27, 10.02) | 9.007 (8.321, 8.541, 9.007, 9.277, 9.414) | 0.90 |  |
| API: observe after a tap, ms | 8031 (8068, 8266, 8031, 8002, 7724) | 7813 (7623, 7813, 8182, 7866, 7340) | 0.97 |  |
| API: observe with the stock tool, ms | 7578 (7578, 7220, 7611, 7762, 7477) | 7250 (7007, 7477, 7250, 7366, 6695) | 0.96 |  |
| API: launch Settings, ms | 7586 (6936, 8661, 7586, 7954, 6788) | 7115 (6721, 7960, 7115, 7591, 6718) | 0.94 |  |
| tap to frame: api round trip (identity), median ms | 0.337 (0.3575, 0.3479, 0.3328, 0.337, 0.3341) | 0.3484 (0.3478, 0.3484, 0.3581, 0.3621, 0.3009) | 1.03 |  |
| tap to frame: touch down reply (API receive + input sent), median ms | 0.6933 (0.6748, 0.7355, 0.6618, 0.6933, 0.6964) | 0.7023 (0.703, 0.7023, 0.7354, 0.7008, 0.679) | 1.01 |  |
| tap to frame: input sent -> first changed frame seen, median ms | 108.5 (107.9, 118.2, 108.5, 103.5, 108.9) | 71.13 (68.35, 71.13, 82, 81.5, 67.62) | 0.66 |  |
| tap to frame: input sent -> first changed frame seen, p90 ms | 505 (505, 528.9, 514.5, 117.9, 496.7) | 87.47 (81.99, 83.08, 87.47, 95.99, 88.6) | 0.17 |  |
| tap to frame: tap -> first changed frame seen, p90 ms | 505.8 (505.8, 529.6, 515.3, 118.7, 497.5) | 88.19 (82.66, 83.83, 88.19, 96.79, 89.28) | 0.17 |  |
| tap to frame: taps without a frame | 0 (0, 0, 0, 0, 0) | 0 (0, 0, 0, 0, 0) |  |  |
| Settings, the boot's first start, ms | 4363 (4190, 5042, 4047, 4369, 4363) | 4164 (3863, 5057, 4164, 4165, 4124) | 0.95 |  |
| Settings, start from the background, ms | 813 (813, 940, 900, 762, 813) | 525 (528, 525, 578, 470, 503) | 0.65 |  |
| Settings, start from the background, `am start -W` by adb, ms | 1306 (1306, 1509, 1414, 1243, 1302) | 1188 (1088, 1188, 1233, 1235, 1016) | 0.91 |  |
| the playground app (Compose), the boot's first start, ms | 1.637e+04 (1.637e+04, 1.695e+04, 1.683e+04, 1.526e+04, 1.542e+04) | 1.247e+04 (1.177e+04, 1.247e+04, 1.274e+04, 1.26e+04, 1.216e+04) | 0.76 |  |
| the playground app (Compose), start from the background, `am start -W` by adb, ms | 1049 (1136, 1025, 1095, 892.2, 1049) | 979.3 (905, 1149, 979.3, 980.2, 948) | 0.93 |  |
| launcher swipes, first run: frames a second | 14.5 (14.62, 13.38, 13.54, 14.5, 15.62) | 20.62 (21.19, 20.27, 20.62, 19.19, 21.42) | 1.42 |  |
| launcher swipes, first run: frame time p50, ms | 61 (61, 69, 69, 61, 57) | 32 (29, 32, 32, 34, 28) | 0.52 |  |
| launcher swipes, first run: frame time p90, ms | 117 (113, 125, 117, 117, 101) | 73 (69, 81, 73, 85, 65) | 0.62 |  |
| launcher swipes, first run: frame time p99, ms | 200 (250, 200, 200, 200, 150) | 150 (150, 150, 150, 150, 150) | 0.75 |  |
| launcher swipes, first run: janky frames, % | 68.7 (65.79, 74.14, 73.3, 68.7, 61.58) | 33.02 (30.67, 33.4, 33.02, 36.87, 26.03) | 0.48 |  |
| launcher swipes, first run: host CPU, cores | 2.029 (2.029, 2.109, 2.112, 2.005, 1.968) | 1.773 (1.706, 1.773, 1.823, 1.776, 1.674) | 0.87 |  |
| launcher swipes, second run: frame time p99, ms | 150 (150, 150, 200, 150, 150) | 117 (125, 117, 125, 117, 105) | 0.78 |  |
| scrolling Settings, first run: frames a second | 22.31 (21.88, 22.27, 22.31, 23.62, 24.62) | 33.42 (35.38, 33, 33, 33.42, 34.54) | 1.50 |  |
| scrolling Settings, first run: frame time p50, ms | 53 (57, 53, 57, 53, 53) | 29 (26, 30, 29, 29, 26) | 0.55 |  |
| scrolling Settings, first run: frame time p90, ms | 77 (81, 77, 81, 73, 73) | 46 (38, 48, 48, 46, 40) | 0.60 |  |
| scrolling Settings, first run: frame time p99, ms | 109 (117, 109, 125, 101, 101) | 69 (57, 69, 73, 69, 61) | 0.63 |  |
| scrolling Settings, first run: janky frames, % | 69.08 (71, 69.08, 72.93, 66.29, 63.75) | 15.97 (9.57, 15.97, 17.13, 17.61, 11.69) | 0.23 |  |
| scrolling Settings, first run: host CPU, cores | 2.17 (2.168, 2.16, 2.28, 2.17, 2.186) | 2.027 (1.973, 2.027, 2.045, 2.042, 1.993) | 0.93 |  |
| scrolling Settings, second run: frame time p90, ms | 77 (77, 69, 81, 73, 77) | 42 (40, 44, 44, 42, 40) | 0.55 |  |
| scrolling Settings, second run: frame time p99, ms | 101 (101, 101, 125, 93, 101) | 65 (61, 65, 65, 61, 69) | 0.64 |  |
| scrolling Settings, second run: host CPU, cores | 2.139 (2.13, 2.139, 2.182, 2.127, 2.146) | 1.983 (1.982, 2.005, 2.023, 1.983, 1.92) | 0.93 |  |
| android-jank.sh on the launcher: frame time p50, ms | 61 (57, 61, 65, 61, 61) | 38 (36, 38, 46, 44, 34) | 0.62 |  |
| android-jank.sh on the launcher: frame time p90, ms | 113 (101, 113, 129, 113, 113) | 85 (85, 85, 97, 93, 81) | 0.75 |  |
| android-jank.sh on the launcher: frames in 20 swipes | 249 (235, 256, 255, 225, 249) | 281 (281, 281, 254, 263, 306) | 1.13 |  |
| android-jank.sh on the launcher: janky frames, % | 69.08 (70.21, 67.97, 72.55, 68.89, 69.08) | 50.53 (45.2, 50.53, 57.09, 52.47, 42.48) | 0.73 |  |
| the guest's clock against the host's, % | 99.96 (99.97, 99.98, 99.95, 99.96, 99.96) | 100 (100, 99.99, 100, 99.99, 100) | 1.00 |  |
| the host's own other guests took, s of CPU | 0.23 (0.23, 0.21, 0.26, 0.31, 0.19) | 0.2 (0.21, 0.2, 0.18, 0.22, 0.18) | 0.87 |  |
| to stop, s | 10.66 (10.66, 10.68, 10.61, 10.66, 10.62) | 0.3226 (0.3777, 0.2739, 0.3259, 0.3226, 0.273) | 0.03 |  |
| tap to frame: tap -> guest kernel event (getevent line, upper bound), median ms | none | 5.339 (4.992, 5.339, 5.645, 5.37, 5.23) |  |  |
| tap to frame: guest kernel event -> SurfaceFlinger present, median ms | none | 61.82 (58, 62.53, 61.82, 62.1, 53.95) |  |  |
| tap to frame: host: tap -> kernel + present -> seen, median ms | none | 19.87 (20.12, 18.63, 20.92, 19.87, 18.68) |  |  |
| all vCPUs' counters at the end of oft-1: blocks, thousands | none | 2.879e+04 (2.879e+04) |  |  |
| all vCPUs' counters at the end of oft-1: lookups, thousands | none | 1.704e+05 (1.704e+05) |  |  |
| all vCPUs' counters at the end of oft-1: entries, thousands | none | 3.111e+05 (3.111e+05) |  |  |
| all vCPUs' counters at the end of oft-2: blocks, thousands | none | 2.889e+04 (2.889e+04) |  |  |
| all vCPUs' counters at the end of oft-2: lookups, thousands | none | 1.76e+05 (1.76e+05) |  |  |
| all vCPUs' counters at the end of oft-2: entries, thousands | none | 3.174e+05 (3.174e+05) |  |  |
| all vCPUs' counters at the end of oft-3: blocks, thousands | none | 2.89e+04 (2.89e+04) |  |  |
| all vCPUs' counters at the end of oft-3: lookups, thousands | none | 1.71e+05 (1.71e+05) |  |  |
| all vCPUs' counters at the end of oft-3: entries, thousands | none | 3.153e+05 (3.153e+05) |  |  |
| all vCPUs' counters at the end of oft-4: blocks, thousands | none | 2.886e+04 (2.886e+04) |  |  |
| all vCPUs' counters at the end of oft-4: lookups, thousands | none | 1.702e+05 (1.702e+05) |  |  |
| all vCPUs' counters at the end of oft-4: entries, thousands | none | 3.155e+05 (3.155e+05) |  |  |
| all vCPUs' counters at the end of oft-5: blocks, thousands | none | 2.873e+04 (2.873e+04) |  |  |
| all vCPUs' counters at the end of oft-5: lookups, thousands | none | 1.632e+05 (1.632e+05) |  |  |
| all vCPUs' counters at the end of oft-5: entries, thousands | none | 3.06e+05 (3.06e+05) |  |  |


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

- qemu: 4 MemTotal:        2019384 kB; 4 MemTotal:        2019380 kB (x3); 4 MemTotal:        2019376 kB
- soft: 4 MemTotal:        2019568 kB (x3); 4 MemTotal:        2019572 kB; 4 MemTotal:        2019580 kB

**Guest: renderer**

- qemu: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)
- soft: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)

**observe came from**

- qemu: {'source': 'uiautomator', 'backend_used': 'stock', 'fallback_reason': "native failed: not_built: the UI server's dex can't be built: the UI server is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME"} (x5)
- soft: {'source': 'uiautomator', 'backend_used': 'stock', 'fallback_reason': "native failed: not_built: the UI server's dex can't be built: the UI server is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME"} (x5)

**launch came from**

- qemu: {'backend_used': 'stock', 'fallback_reason': 'native failed: the settings agent is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME'} (x5)
- soft: {'backend_used': 'stock', 'fallback_reason': 'native failed: the settings agent is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME'} (x5)

**Settings: cold starts' LaunchState**

- qemu: COLD COLD COLD COLD COLD COLD (x5)
- soft: COLD COLD COLD COLD COLD COLD (x5)

**the playground app (Compose): cold starts' LaunchState**

- qemu: COLD COLD COLD COLD COLD (x5)
- soft: COLD COLD COLD COLD COLD (x5)

**emu's trouble**

- qemu: emu: /workspaces/x86-hive/sdk/simee/qemu/simee-#.12.24.1/bin/qemu-system-x86_64 -nodefaults -no-user-config -display none -M pc,memory-backend=mem -accel tcg,th (x5); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-as.sock","type":"unix"},"x-no-posted-writes":true}: war (x5); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-pipe.sock","type":"unix"},"x-no-posted-writes":true,"ad (x5); emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x5)
- soft: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x5)

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28

**The host**: 10 boots, all behind the quiet gate, 5 of them after a wait; most steal in one: 0.01 % of the CPU time (ui-qemu-4). Each boot is in boots.tsv.

**Thrown away for steal**, over 1.0 % in a boot (cells, not boots): qemu 0, soft 0


**What didn't work**

- nothing

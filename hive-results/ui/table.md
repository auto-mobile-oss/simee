## ui, 3 rounds, on Intel(R) Xeon(R) Processor @ 3.60GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | qemu | soft | soft-copies | soft / qemu |  | soft-copies / soft |  |
|---|---|---|---|---|---|---|---|
| launcher swipes, second run: frames a second | 14.85 (14.85, 11.15, 15.92) | 19.54 (18.85, 19.54, 20.92) | 19.27 (19.27, 22.62, 18.35) | 1.32 | too noisy | 0.99 | level or not shown |
| launcher swipes, second run: frame time p50, ms | 57 (57, 93, 57) | 38 (40, 38, 34) | 40 (40, 30, 42) | 0.67 | too noisy | 1.05 | too noisy |
| launcher swipes, second run: frame time p90, ms | 105 (105, 150, 101) | 81 (81, 81, 65) | 81 (81, 61, 93) | 0.77 | too noisy | 1.00 | level or not shown |
| launcher swipes, second run: janky frames, % | 68.91 (68.91, 88.97, 64.01) | 45.67 (47.14, 45.67, 36.4) | 47.31 (47.31, 30.95, 49.27) | 0.66 | **better** | 1.04 | level or not shown |
| launcher swipes, second run: host CPU, cores | 1.988 (1.988, 2.189, 1.923) | 1.662 (1.693, 1.662, 1.655) | 1.716 (1.729, 1.656, 1.716) | 0.84 | **better** | 1.03 | level or not shown |
| scrolling Settings, second run: frames a second | 23.27 (23.27, 21.27, 23.65) | 32.58 (35.69, 32.58, 27.15) | 38.15 (38.31, 36.65, 38.15) | 1.40 | **better** | 1.17 | **better** |
| scrolling Settings, second run: frame time p50, ms | 53 (48, 61, 53) | 32 (28, 32, 42) | 22 (22, 22, 21) | 0.60 | too noisy | 0.69 | too noisy |
| scrolling Settings, second run: janky frames, % | 69.43 (59.83, 80.83, 69.43) | 25.03 (13.36, 25.03, 48.16) | 4.92 (4.92, 8.92, 4.74) | 0.36 | too noisy | 0.20 | too noisy |
| Settings, cold start, ms | 4625 (4093, 5385, 4625) | 3330 (2548, 3330, 3839) | 3303 (5555, 3262, 3303) | 0.72 | too noisy | 0.99 | too noisy |
| the playground app (Compose), cold start, ms | 1.454e+04 (1.284e+04, 1.806e+04, 1.454e+04) | 9205 (8833, 9594, 9205) | 1.123e+04 (1.234e+04, 9530, 1.123e+04) | 0.63 | too noisy | 1.22 | too noisy |
| the playground app (Compose), start from the background, ms | 546.5 (491, 939, 546.5) | 381.5 (321.5, 381.5, 387.5) | 456.5 (456.5, 427, 602.5) | 0.70 | too noisy | 1.20 | too noisy |
| tap to frame: tap -> first changed frame seen, median ms | 101.7 (126, 92.74, 101.7) | 66.94 (66.94, 114.6, 66.14) | 66.13 (66.43, 66.13, 66.06) | 0.66 | too noisy | 0.99 | too noisy |
| API: tap, then a screenshot, ms | 22.5 (22.5, 24.24, 18.4) | 17.69 (17.69, 16.97, 29.35) | 23.61 (23.61, 30.1, 17.26) | 0.79 | too noisy | 1.33 | too noisy |
| API: observe, ms | 7805 (7805, 7901, 7662) | 7262 (7210, 7833, 7262) | 6838 (6733, 8184, 6838) | 0.93 | level or not shown | 0.94 | too noisy |
| *Only to explain:* | | | | | | | |
| from a completed boot until it uses less than a core, s | 70.57 (70.57, 75.55, 70.46) | 45.34 (40.26, 50.47, 45.34) | 55.57 (85.93, 55.46, 55.57) | 0.64 |  | 1.23 |  |
| API: tap, ms | 8.701 (8.701, 8.701, 9.08) | 8.743 (9.13, 8.715, 8.743) | 8.779 (9.049, 8.746, 8.779) | 1.00 |  | 1.00 |  |
| API: screenshot to a file, ms | 12.52 (12.58, 11.74, 12.52) | 7.862 (7.862, 7.446, 11.28) | 11.3 (11.3, 19.73, 7.654) | 0.63 |  | 1.44 |  |
| API: the first observe, which starts its reader, s | 9.268 (8.454, 11.23, 9.268) | 7.715 (7.602, 7.715, 11.45) | 10.01 (10.01, 13.21, 7.684) | 0.83 |  | 1.30 |  |
| API: observe after a tap, ms | 8002 (8002, 7710, 8087) | 7592 (6961, 1.04e+04, 7592) | 6775 (6588, 6775, 7052) | 0.95 |  | 0.89 |  |
| API: observe with the stock tool, ms | 7469 (7557, 7469, 7068) | 6564 (6564, 6162, 7083) | 6180 (6180, 6030, 6236) | 0.88 |  | 0.94 |  |
| API: launch Settings, ms | 7488 (7488, 7949, 6604) | 6827 (5673, 7522, 6827) | 8484 (8484, 9472, 6288) | 0.91 |  | 1.24 |  |
| tap to frame: api round trip (identity), median ms | 0.278 (0.2962, 0.1925, 0.278) | 0.2088 (0.2088, 0.2256, 0.1958) | 0.2176 (0.2096, 0.2204, 0.2176) | 0.75 |  | 1.04 |  |
| tap to frame: touch down reply (API receive + input sent), median ms | 0.6607 (0.7101, 0.4161, 0.6607) | 0.4593 (0.4593, 0.4664, 0.4062) | 0.4481 (0.4339, 0.4525, 0.4481) | 0.70 |  | 0.98 |  |
| tap to frame: input sent -> first changed frame seen, median ms | 101.1 (125.2, 92.35, 101.1) | 66.31 (66.31, 114.1, 65.68) | 65.65 (66.02, 65.65, 65.61) | 0.66 |  | 0.99 |  |
| tap to frame: input sent -> first changed frame seen, p90 ms | 117 (528.8, 109.9, 117) | 69.33 (69.33, 497.1, 67.2) | 70.57 (72.13, 68.62, 70.57) | 0.59 |  | 1.02 |  |
| tap to frame: tap -> first changed frame seen, p90 ms | 117.7 (529.5, 110.3, 117.7) | 69.93 (69.93, 497.5, 67.6) | 71.16 (72.53, 69.21, 71.16) | 0.59 |  | 1.02 |  |
| tap to frame: taps without a frame | 0 (0, 0, 0) | 0 (0, 0, 0) | 0 (0, 0, 0) |  |  |  |  |
| Settings, the boot's first start, ms | 3963 (3816, 5630, 3963) | 3757 (3452, 5872, 3757) | 4657 (8880, 4258, 4657) | 0.95 |  | 1.24 |  |
| Settings, start from the background, ms | 969 (887, 969, 1282) | 614 (461, 614, 661) | 568 (817, 530, 568) | 0.63 |  | 0.93 |  |
| Settings, start from the background, `am start -W` by adb, ms | 1602 (1384, 1602, 2047) | 1216 (958.9, 1216, 1557) | 1123 (1828, 1061, 1123) | 0.76 |  | 0.92 |  |
| the playground app (Compose), the boot's first start, ms | 1.822e+04 (1.424e+04, 2.229e+04, 1.822e+04) | 1.092e+04 (1.019e+04, 1.092e+04, 1.74e+04) | 1.322e+04 (1.492e+04, 1.224e+04, 1.322e+04) | 0.60 |  | 1.21 |  |
| the playground app (Compose), start from the background, `am start -W` by adb, ms | 1044 (1013, 2161, 1044) | 948.6 (858.2, 948.6, 950) | 974.5 (974.5, 919.2, 1290) | 0.91 |  | 1.03 |  |
| launcher swipes, first run: frames a second | 14.04 (14.04, 8.538, 16.04) | 19.27 (18.69, 19.27, 19.46) | 19.23 (17.42, 22.12, 19.23) | 1.37 |  | 1.00 |  |
| launcher swipes, first run: frame time p50, ms | 65 (65, 133, 53) | 36 (38, 36, 36) | 32 (42, 30, 32) | 0.55 |  | 0.89 |  |
| launcher swipes, first run: frame time p90, ms | 121 (121, 300, 101) | 77 (81, 77, 73) | 81 (93, 65, 81) | 0.64 |  | 1.05 |  |
| launcher swipes, first run: frame time p99, ms | 250 (250, 650, 200) | 200 (200, 200, 150) | 250 (250, 150, 300) | 0.80 |  | 1.25 |  |
| launcher swipes, first run: janky frames, % | 70.14 (70.14, 92.34, 60.19) | 43.51 (47.94, 43.51, 41.11) | 36.6 (51.21, 28.35, 36.6) | 0.62 |  | 0.84 |  |
| launcher swipes, first run: host CPU, cores | 2.025 (2.025, 2.353, 1.983) | 1.751 (1.863, 1.751, 1.747) | 1.744 (1.766, 1.672, 1.744) | 0.86 |  | 1.00 |  |
| launcher swipes, second run: frame time p99, ms | 150 (150, 250, 150) | 150 (150, 150, 125) | 150 (150, 113, 150) | 1.00 |  | 1.00 |  |
| scrolling Settings, first run: frames a second | 24.31 (23.46, 24.58, 24.31) | 32.88 (33.77, 30.12, 32.88) | 36.88 (37.58, 36.88, 35.04) | 1.35 |  | 1.12 |  |
| scrolling Settings, first run: frame time p50, ms | 48 (53, 48, 48) | 32 (32, 34, 31) | 24 (23, 24, 25) | 0.67 |  | 0.75 |  |
| scrolling Settings, first run: frame time p90, ms | 73 (73, 69, 73) | 48 (42, 53, 48) | 36 (34, 36, 42) | 0.66 |  | 0.75 |  |
| scrolling Settings, first run: frame time p99, ms | 97 (117, 89, 97) | 65 (65, 89, 65) | 57 (57, 57, 61) | 0.67 |  | 0.88 |  |
| scrolling Settings, first run: janky frames, % | 63.61 (63.61, 60.56, 64.24) | 20.47 (17.77, 31.93, 20.47) | 8.55 (8.09, 8.55, 14.05) | 0.32 |  | 0.42 |  |
| scrolling Settings, first run: host CPU, cores | 2.173 (2.196, 2.133, 2.173) | 1.885 (1.93, 1.863, 1.885) | 1.847 (1.847, 1.906, 1.801) | 0.87 |  | 0.98 |  |
| scrolling Settings, second run: frame time p90, ms | 73 (73, 81, 69) | 48 (40, 48, 61) | 31 (30, 36, 31) | 0.66 |  | 0.65 |  |
| scrolling Settings, second run: frame time p99, ms | 105 (105, 113, 89) | 69 (57, 69, 77) | 44 (44, 61, 44) | 0.66 |  | 0.64 |  |
| scrolling Settings, second run: host CPU, cores | 2.106 (2.112, 2.106, 2.093) | 1.846 (1.9, 1.846, 1.744) | 1.76 (1.743, 1.76, 1.761) | 0.88 |  | 0.95 |  |
| android-jank.sh on the launcher: frame time p50, ms | 73 (65, 97, 73) | 46 (44, 46, 57) | 44 (46, 44, 34) | 0.63 |  | 0.96 |  |
| android-jank.sh on the launcher: frame time p90, ms | 150 (113, 200, 150) | 113 (93, 113, 129) | 93 (113, 93, 73) | 0.75 |  | 0.82 |  |
| android-jank.sh on the launcher: frames in 20 swipes | 244 (257, 223, 244) | 264 (292, 264, 247) | 296 (283, 296, 334) | 1.08 |  | 1.12 |  |
| android-jank.sh on the launcher: janky frames, % | 80.74 (73.93, 88.79, 80.74) | 62.12 (59.25, 62.12, 65.18) | 54.39 (61.13, 54.39, 44.61) | 0.77 |  | 0.88 |  |
| the guest's clock against the host's, % | 99.99 (99.99, 99.98, 99.99) | 99.99 (99.99, 99.99, 99.99) | 99.99 (99.99, 99.97, 99.99) | 1.00 |  | 1.00 |  |
| the host's own other guests took, s of CPU | 2.34 (1.38, 85.58, 2.34) | 59.01 (13, 126.2, 59.01) | 82.04 (285.8, 82.04, 47.26) | 25.22 |  | 1.39 |  |
| to stop, s | 10.5 (10.5, 10.5, 10.35) | 0.1673 (0.1673, 0.1688, 0.1667) | 0.1187 (0.1187, 0.1678, 0.1176) | 0.02 |  | 0.71 |  |
| tap to frame: tap -> guest kernel event (getevent line, upper bound), median ms | none | 6.23 (5.036, 14.58, 6.23) | 4.561 (4.581, 4.279, 4.561) |  |  | 0.73 |  |
| tap to frame: guest kernel event -> SurfaceFlinger present, median ms | none | 52.12 (51.6, 91.98, 52.12) | 51.24 (51.07, 51.24, 51.52) |  |  | 0.98 |  |
| tap to frame: host: tap -> kernel + present -> seen, median ms | none | 15.13 (15.71, 15.13, 14.13) | 15 (15.85, 15, 14.76) |  |  | 0.99 |  |
| all vCPUs' counters at the end of oft-1: blocks, thousands | none | 2.87e+04 (2.87e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-1: lookups, thousands | none | 1.637e+05 (1.637e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-1: entries, thousands | none | 3.037e+05 (3.037e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-1: blocks, thousands | none | none | 2.878e+04 (2.878e+04) |  |  |  |  |
| all vCPUs' counters at the end of ies-1: copied, thousands | none | none | 1.706e+04 (1.706e+04) |  |  |  |  |
| all vCPUs' counters at the end of ies-1: lookups, thousands | none | none | 2.045e+05 (2.045e+05) |  |  |  |  |
| all vCPUs' counters at the end of ies-1: entries, thousands | none | none | 3.509e+05 (3.509e+05) |  |  |  |  |
| all vCPUs' counters at the end of oft-2: blocks, thousands | none | 2.871e+04 (2.871e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-2: lookups, thousands | none | 1.839e+05 (1.839e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-2: entries, thousands | none | 3.267e+05 (3.267e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of ies-2: blocks, thousands | none | none | 2.875e+04 (2.875e+04) |  |  |  |  |
| all vCPUs' counters at the end of ies-2: copied, thousands | none | none | 1.707e+04 (1.707e+04) |  |  |  |  |
| all vCPUs' counters at the end of ies-2: lookups, thousands | none | none | 1.814e+05 (1.814e+05) |  |  |  |  |
| all vCPUs' counters at the end of ies-2: entries, thousands | none | none | 3.234e+05 (3.234e+05) |  |  |  |  |
| all vCPUs' counters at the end of ies-3: blocks, thousands | none | none | 2.856e+04 (2.856e+04) |  |  |  |  |
| all vCPUs' counters at the end of ies-3: copied, thousands | none | none | 1.705e+04 (1.705e+04) |  |  |  |  |
| all vCPUs' counters at the end of ies-3: lookups, thousands | none | none | 1.705e+05 (1.705e+05) |  |  |  |  |
| all vCPUs' counters at the end of ies-3: entries, thousands | none | none | 3.12e+05 (3.12e+05) |  |  |  |  |
| all vCPUs' counters at the end of oft-3: blocks, thousands | none | 2.88e+04 (2.88e+04) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-3: lookups, thousands | none | 1.733e+05 (1.733e+05) | none |  |  |  |  |
| all vCPUs' counters at the end of oft-3: entries, thousands | none | 3.152e+05 (3.152e+05) | none |  |  |  |  |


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
- soft: 4 MemTotal:        2019568 kB; 4 MemTotal:        2019572 kB (x2)
- soft-copies: 4 MemTotal:        2019572 kB; 4 MemTotal:        2019568 kB; 4 MemTotal:        2019576 kB

**observe came from**

- qemu: {'source': 'uiautomator', 'backend_used': 'stock', 'fallback_reason': "native failed: not_built: the UI server's dex can't be built: the UI server is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME"} (x3)
- soft: {'source': 'uiautomator', 'backend_used': 'stock', 'fallback_reason': "native failed: not_built: the UI server's dex can't be built: the UI server is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME"} (x3)
- soft-copies: {'source': 'uiautomator', 'backend_used': 'stock', 'fallback_reason': "native failed: not_built: the UI server's dex can't be built: the UI server is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME"} (x3)

**launch came from**

- qemu: {'backend_used': 'stock', 'fallback_reason': 'native failed: the settings agent is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME'} (x3)
- soft: {'backend_used': 'stock', 'fallback_reason': 'native failed: the settings agent is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME'} (x3)
- soft-copies: {'backend_used': 'stock', 'fallback_reason': 'native failed: the settings agent is compiled on this host and found no javac: install a JDK (11 or later), or set SIMEE_JAVAC or JAVA_HOME'} (x3)

**Settings: cold starts' LaunchState**

- qemu: COLD COLD COLD COLD COLD COLD (x3)
- soft: COLD COLD COLD COLD COLD COLD (x3)
- soft-copies: COLD COLD COLD COLD COLD COLD (x3)

**the playground app (Compose): cold starts' LaunchState**

- qemu: COLD COLD COLD COLD COLD (x3)
- soft: COLD COLD COLD COLD COLD (x3)
- soft-copies: COLD COLD COLD COLD COLD (x3)

**emu's trouble**

- qemu: emu: /workspaces/x86-hive/sdk/simee/qemu/simee-#.12.24.1/bin/qemu-system-x86_64 -nodefaults -no-user-config -display none -M pc,memory-backend=mem -accel tcg,th (x3); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-as.sock","type":"unix"},"x-no-posted-writes":true}: war (x3); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-pipe.sock","type":"unix"},"x-no-posted-writes":true,"ad (x3); emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x3)
- soft: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x3)
- soft-copies: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x3)

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28 copies = 8e9917b36b86864af40f7126645dbec59caa2483

**The host**: 9 boots, all behind the quiet gate, 4 of them after a wait; most steal in one: 7.77 % of the CPU time (ui-soft-copies-1). Each boot is in boots.tsv.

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

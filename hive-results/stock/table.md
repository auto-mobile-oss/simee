## stock, 5 of 5 rounds, on Intel(R) Xeon(R) Processor @ 2.20GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | stock | qemu | soft | soft / stock |  | qemu / stock |  |
|---|---|---|---|---|---|---|---|
| first boot, s | 3600 (2928, 3600, 3600, 3600, 3600); round 2: over 3600, round 3: over 3600, round 4: over 3600, round 5: over 3600 | 273.8 (257.2, 258.7, 301.8, 309.4, 273.8) | 232.3 (222, 230, 232.3, 251.5, 233.4) | 0.06 | **better** | 0.08 | **better** |
| second boot, s | 3225 (962.5, 996, 3600, 3600, 3225); round 3: over 3600, round 4: over 3600 | 119.2 (119.2, 114.4, 151, 128.5, 119.1) | 84.29 (79.72, 80.06, 84.29, 93.11, 85.33) | 0.03 | **better** | 0.04 | **better** |
| second boot, host CPU seconds | 1153 (1153, 1078, 3455) | 289.6 (289.6, 276.9, 387.7, 319.6, 287.2) | 198.3 (187.5, 187.7, 198.3, 223.1, 206) | 0.17 | too few rounds | 0.25 | too few rounds |
| host CPU 60 to 120 s after a boot, cores | 1.592 (1.592, 1.061, 1.612) | 0.7861 (0.7861, 0.6906, 1.712, 1.031, 0.6947) | 0.2691 (0.2722, 0.2743, 0.2482, 0.2691, 0.2543) | 0.17 | too few rounds | 0.49 | too few rounds |
| idle: host CPU 240 to 300 s after a boot, cores | 1.064 (1.064, 1.055, 1.485) | 0.4275 (0.4275, 0.4104, 0.4565, 0.4521, 0.396) | 0.2309 (0.2285, 0.2316, 0.2304, 0.2404, 0.2309) | 0.22 | too few rounds | 0.40 | too few rounds |
| memory: proportional set of all processes, MB | 2950 (3094, 2950, 2399) | 3391 (3391, 3389, 3395, 3372, 3391) | 2663 (2678, 2669, 2663, 2657, 2659) | 0.90 | too few rounds | 1.15 | too few rounds |
| *Only to explain:* | | | | | | | |
| first boot, host CPU seconds | 3297 (3297) | 588.1 (540.7, 535, 668.6, 690.6, 588.1) | 442.1 (419.3, 438.2, 442.5, 513.4, 442.1) | 0.13 |  | 0.18 |  |
| the first boot's host CPU 60 to 120 s after a boot, cores | 1.07 (1.07) | 2.295 (1.642, 1.792, 3.545, 2.901, 2.295) | 0.3324 (0.3196, 0.3324, 0.3304, 0.7764, 0.4578) | 0.31 |  | 2.14 |  |
| the first boot's idle: host CPU 240 to 300 s after a boot, cores | 1.151 (1.151) | 0.4367 (0.4093, 0.4194, 0.4559, 0.4436, 0.4367) | 0.2461 (0.1996, 0.2488, 0.2371, 0.2733, 0.2461) | 0.21 |  | 0.38 |  |
| the first boot's memory: proportional set of all processes, MB | 3997 (3997) | 3525 (3543, 3552, 3523, 3514, 3525) | 2748 (2750, 2748, 2745, 2745, 2749) | 0.69 |  | 0.88 |  |
| the first boot's memory: sum of the peaks of the resident sets, MB | 3997 (3997) | 3660 (3669, 3692, 3659, 3656, 3660) | 3022 (3029, 3022, 3022, 3022, 3024) | 0.76 |  | 0.92 |  |
| to stop, s | 0.9018 (0.4891, 0.9531, 0.9018, 1.131, 0.8234) | 5.279 (5.279, 5.278, 5.312, 5.284, 5.279) | 0.11 (0.1119, 0.11, 0.08638, 0.08714, 0.1114) | 0.12 |  | 5.85 |  |
| memory: sum of the peaks of the resident sets, MB | 3061 (3094, 2950, 3061) | 3465 (3462, 3466, 3469, 3444, 3465) | 2938 (2954, 2946, 2938, 2932, 2933) | 0.96 |  | 1.13 |  |
| all vCPUs' counters at the end of first: blocks, thousands | none | none | 9469 (9410, 9486, 9466, 9684, 9469) |  |  |  |  |
| all vCPUs' counters at the end of first: lookups, thousands | none | none | 6.893e+04 (6.531e+04, 6.893e+04, 6.565e+04, 6.974e+04, 7.053e+04) |  |  |  |  |
| all vCPUs' counters at the end of first: entries, thousands | none | none | 1.42e+05 (1.362e+05, 1.42e+05, 1.376e+05, 1.433e+05, 1.42e+05) |  |  |  |  |
| all vCPUs' counters at the end of econd: blocks, thousands | none | none | 6786 (6756, 6756, 6792, 6819, 6786) |  |  |  |  |
| all vCPUs' counters at the end of econd: lookups, thousands | none | none | 4.413e+04 (4.308e+04, 4.446e+04, 4.55e+04, 4.413e+04, 4.377e+04) |  |  |  |  |
| all vCPUs' counters at the end of econd: entries, thousands | none | none | 8.625e+04 (8.499e+04, 8.747e+04, 8.782e+04, 8.625e+04, 8.613e+04) |  |  |  |  |


**The guest's CPU, as emu says**

- stock: the SDK emulator, started with -accel off; it says: INFO         | Android emulator version 37.3.10.0 (build_id 16970787) (CL:N/A); WARNING      | x86_64 emulation may not work without hardware acceleration!; TCG doesn't support requested feature: CPUID.01H:ECX.avx [bit 28]; TCG doesn't support requested feature: CPUID.01H:ECX.f16c [bit 29]; /dev/kvm: No such file or directory, 0 KVM files held (x10)
- qemu: emu: software mode: QEMU 11.1 at /workspaces/x86-hive/sdk/simee/qemu/simee-2026.12.24.1/bin/qemu-system-x86_64, guest CPU on TCG (-accel off); /dev/kvm: No such file or directory, 0 KVM files held (x10)
- soft: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x10)

**Guest: clock source**

- stock: tsc (x4)
- qemu: tsc (x10)
- soft: tsc (x10)

**Guest: ro.hw_timeout_multiplier**

- stock: unset (x4)
- qemu: 10 (x10)
- soft: 10 (x10)

**Guest: CPU flags**

- stock: fpu de pse tsc msr pae mce cx8 apic sep mtrr pge mca cmov pse36 clflush mmx fxsr sse sse2 ht syscall nx lm rep_good nopl cpuid pni pclmulqdq ssse3 cx16 sse4_1 sse4_2 popcnt aes hypervisor lahf_lm abm pti (x4)
- qemu: fpu de pse tsc msr pae mce cx8 apic sep mtrr pge mca cmov pat pse36 clflush acpi mmx fxsr sse sse2 ss ht syscall nx mmxext pdpe1gb rdtscp lm 3dnowext 3dnow nopl cpuid pni pclmulqdq monitor ssse3 fma cx16 pcid sse4_1 sse4_2 x2apic movbe popcnt aes xsave avx f16c rdrand hypervisor lahf_lm cmp_legacy svm cr8_legacy abm sse4a 3dnowprefetch vmmcall fsgsbase bmi1 avx2 smep bmi2 mpx rdseed adx smap clflushopt clwb sha_ni xsaveopt xgetbv1 xsaveerptr wbnoinvd arat npt vgif umip pku ospke vaes rdpid (x10)
- soft: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 ht syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x10)

**Guest: CPUs, memory**

- stock: 4 MemTotal:        2531832 kB; 4 MemTotal:        2531840 kB (x2); 4 MemTotal:        2531836 kB
- qemu: 4 MemTotal:        2019380 kB (x8); 4 MemTotal:        2019376 kB (x2)
- soft: 4 MemTotal:        2019572 kB (x5); 4 MemTotal:        2019568 kB (x5)

**Guest: renderer**

- stock: debug.renderengine.backend=skiaglthreaded; ro.hardware.egl=emulation; ro.hardware.vulkan=ranchu (x4)
- qemu: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x10)
- soft: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x10)

**Guest: is there a package, window and activity service**

- stock: Service package: not found; Service window: not found; Service activity: not found;  (x2); Service package: found; Service window: found; Service activity: found;  (x2)
- qemu: Service package: found; Service window: found; Service activity: found;  (x10)
- soft: Service package: found; Service window: found; Service activity: found;  (x10)

**Host: renderer**

- qemu: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x10)
- soft: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x10)

**emu's trouble**

- qemu: emu: /workspaces/x86-hive/sdk/simee/qemu/simee-#.12.24.1/bin/qemu-system-x86_64 -nodefaults -no-user-config -display none -M pc,memory-backend=mem -accel tcg,th (x10); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-as.sock","type":"unix"},"x-no-posted-writes":true}: war (x10); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-pipe.sock","type":"unix"},"x-no-posted-writes":true,"ad (x10); emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x10)
- soft: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x10)

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28 the SDK emulator = 37.3.10, build 16970787

**The host**: 30 boots, all behind the quiet gate, 1 of them after a wait; most steal in one: 0.02 % of the CPU time (stock-qemu-3-second). Each boot is in boots.tsv.

**Thrown away for steal**, over 1.0 % in a boot (cells, not boots): stock 0, qemu 0, soft 0


**What didn't work**

- round 2, stock, stock-stock-2-first: boot: not completed
- round 3, stock, stock-stock-3-first: boot: not completed
- round 3, stock, stock-stock-3-second: boot: not completed
- round 4, stock, stock-stock-4-first: boot: not completed
- round 4, stock, stock-stock-4-second: boot: not completed
- round 5, stock, stock-stock-5-first: boot: not completed

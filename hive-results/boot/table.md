## boot, 5 of 5 rounds, on Intel(R) Xeon(R) Processor @ 2.20GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | qemu | soft | soft / qemu |  |
|---|---|---|---|---|
| first boot, s | 253.6 (251.4, 253.6, 249.8, 255.5, 276.1) | 225.9 (225.9, 223.7, 224.8, 226, 234.6) | 0.89 | **better** |
| first boot, host CPU seconds | 525.2 (518.2, 529.5, 519.7, 525.2, 584.4) | 421.5 (421.5, 419.8, 421, 422.6, 437.9) | 0.80 | **better** |
| second boot, s | 122.1 (114.3, 122.1, 116.7, 123.9, 124.4) | 82.91 (80.61, 79.9, 83.09, 82.91, 87.48) | 0.68 | **better** |
| second boot, host CPU seconds | 289.1 (270.4, 289.1, 275.7, 297.5, 298.5) | 192 (185.9, 184.3, 192.5, 192, 205.8) | 0.66 | **better** |
| host CPU 60 to 120 s after a boot, cores | 0.779 (0.7255, 0.8337, 0.6729, 0.7981, 0.779) | 0.2299 (0.2251, 0.2299, 0.2319, 0.2273, 0.3242) | 0.30 | **better** |
| idle: host CPU 240 to 300 s after a boot, cores | 0.3534 (0.3381, 0.3534, 0.3427, 0.392, 0.4005) | 0.2204 (0.2113, 0.2204, 0.2214, 0.2191, 0.2647) | 0.62 | **better** |
| memory: proportional set of all processes, MB | 3396 (3396, 3405, 3395, 3396, 3417) | 2664 (2667, 2669, 2662, 2650, 2664) | 0.78 | **better** |
| *Only to explain:* | | | | |
| first boot, to the launcher, s | 280.8 (278.3, 288.4, 277.5, 280.8, 303.8) | 241.7 (241.7, 240, 241.1, 242.1, 252.4) | 0.86 |  |
| to stop, s | 10.56 (10.51, 10.56, 10.66, 10.57, 10.56) | 0.3011 (0.2801, 0.2034, 0.3242, 0.3011, 0.3099) | 0.03 |  |
| second boot, to the launcher, s | 145.4 (135.5, 145.4, 138.6, 146.7, 148.7) | 97.4 (94.56, 92.92, 97.5, 97.4, 103.2) | 0.67 |  |
| memory: sum of the peaks of the resident sets, MB | 3468 (3466, 3479, 3466, 3468, 3494) | 2937 (2942, 2945, 2935, 2925, 2937) | 0.85 |  |
| the host's own other guests took, s of CPU | 0.09 (0.07, 0.09, 0.12, 0.09, 0.08) | 0.08 (0.06, 0.07, 0.08, 0.09, 0.1) | 0.89 |  |
| all vCPUs' counters at the end of first: blocks, thousands | none | 7258 (7259, 7353, 7258, 7212, 7241) |  |  |
| all vCPUs' counters at the end of first: lookups, thousands | none | 4.209e+04 (4.266e+04, 4.203e+04, 4.305e+04, 4.191e+04, 4.209e+04) |  |  |
| all vCPUs' counters at the end of first: entries, thousands | none | 8.413e+04 (8.413e+04, 8.264e+04, 8.464e+04, 8.227e+04, 8.421e+04) |  |  |
| all vCPUs' counters at the end of econd: blocks, thousands | none | 6152 (6133, 6152, 6133, 6170, 6162) |  |  |
| all vCPUs' counters at the end of econd: lookups, thousands | none | 4.215e+04 (4.215e+04, 4.163e+04, 4.23e+04, 4.207e+04, 4.309e+04) |  |  |
| all vCPUs' counters at the end of econd: entries, thousands | none | 8.442e+04 (8.393e+04, 8.264e+04, 8.442e+04, 8.514e+04, 8.549e+04) |  |  |


**Host: renderer**

- qemu: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x10)
- soft: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x10)

**The guest's CPU, as emu says**

- qemu: emu: software mode: QEMU 11.1 at /workspaces/x86-hive/sdk/simee/qemu/simee-2026.12.24.1/bin/qemu-system-x86_64, guest CPU on TCG (-accel off); /dev/kvm: No such file or directory, 0 KVM files held (x10)
- soft: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x10)

**emu's trouble**

- qemu: emu: /workspaces/x86-hive/sdk/simee/qemu/simee-#.12.24.1/bin/qemu-system-x86_64 -nodefaults -no-user-config -display none -M pc,memory-backend=mem -accel tcg,th (x10); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-as.sock","type":"unix"},"x-no-posted-writes":true}: war (x10); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-pipe.sock","type":"unix"},"x-no-posted-writes":true,"ad (x10); emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x10)
- soft: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x10)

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

- qemu: 4 MemTotal:        2019380 kB (x4); 4 MemTotal:        2019384 kB
- soft: 4 MemTotal:        2019572 kB (x4); 4 MemTotal:        2019568 kB

**Guest: renderer**

- qemu: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)
- soft: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28

**The host**: 20 boots, all behind the quiet gate, 11 of them after a wait; most steal in one: 0.01 % of the CPU time (boot-soft-5-first). Each boot is in boots.tsv.

**Thrown away for steal**, over 1.0 % in a boot (cells, not boots): qemu 0, soft 0


**What didn't work**

- nothing

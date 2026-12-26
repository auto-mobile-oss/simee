## boot, 5 of 5 rounds, on Intel(R) Xeon(R) Processor @ 3.60GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | qemu | soft | soft / qemu |  |
|---|---|---|---|---|
| first boot, s | 235.4 (236.3, 224.2, 242.2, 235.4, 234.6) | 199.1 (201.7, 180.8, 202.3, 199.1, 178) | 0.85 | too noisy |
| first boot, host CPU seconds | 553.7 (553.7, 528.1, 590.8, 523.9, 562.3) | 390.7 (394.7, 362, 390.7, 388.9, 398.8) | 0.71 | **better** |
| second boot, s | 110.8 (114.2, 120.1, 107, 101.7, 110.8) | 73.81 (81.31, 73.81, 72.84, 70.46, 74.13) | 0.67 | **better** |
| second boot, host CPU seconds | 292.8 (292.8, 321.1, 264, 255.1, 292.9) | 175.6 (211.4, 175.6, 172.6, 167.2, 194) | 0.60 | **better** |
| host CPU 60 to 120 s after a boot, cores | 0.9725 (1.561, 1.491, 0.6926, 0.6323, 0.9725) | 0.2406 (0.2481, 0.2343, 0.2406, 0.2121, 0.2503) | 0.25 | too noisy |
| idle: host CPU 240 to 300 s after a boot, cores | 0.3333 (0.3854, 0.3268, 0.3562, 0.3269, 0.3333) | 0.2139 (0.211, 0.1986, 0.225, 0.2139, 0.2441) | 0.64 | **better** |
| memory: proportional set of all processes, MB | 3383 (3383, 3353, 3402, 3369, 3385) | 2661 (2670, 2661, 2650, 2661, 2663) | 0.79 | **better** |
| *Only to explain:* | | | | |
| first boot, to the launcher, s | 274.8 (278.9, 262.5, 279.5, 266.5, 274.8) | 213.1 (218.2, 194.1, 215.7, 213.1, 199.4) | 0.78 |  |
| to stop, s | 10.42 (10.48, 10.42, 10.45, 10.4, 10.42) | 0.1311 (0.1465, 0.1175, 0.1311, 0.1492, 0.1256) | 0.01 |  |
| second boot, to the launcher, s | 141 (144.2, 152.8, 129.3, 122.7, 141) | 87.29 (96.67, 87.29, 84.15, 81.86, 91.2) | 0.62 |  |
| memory: sum of the peaks of the resident sets, MB | 3453 (3453, 3424, 3472, 3441, 3457) | 2936 (2946, 2934, 2924, 2936, 2936) | 0.85 |  |
| the host's own other guests took, s of CPU | 0.43 (6.58, 0.35, 7.34, 0.26, 0.43) | 0.32 (3.07, 1.06, 0.28, 0.27, 0.32) | 0.74 |  |
| all vCPUs' counters at the end of first: blocks, thousands | none | 7242 (7155, 7184, 7249, 7242, 7310) |  |  |
| all vCPUs' counters at the end of first: lookups, thousands | none | 4.231e+04 (4.231e+04, 4.116e+04, 4.609e+04, 4.188e+04, 4.293e+04) |  |  |
| all vCPUs' counters at the end of first: entries, thousands | none | 8.23e+04 (8.225e+04, 8.113e+04, 8.581e+04, 8.23e+04, 8.602e+04) |  |  |
| all vCPUs' counters at the end of econd: blocks, thousands | none | 6149 (6170, 6160, 6105, 6097, 6149) |  |  |
| all vCPUs' counters at the end of econd: lookups, thousands | none | 4.185e+04 (4.396e+04, 4.18e+04, 4.185e+04, 4.11e+04, 4.261e+04) |  |  |
| all vCPUs' counters at the end of econd: entries, thousands | none | 8.385e+04 (8.657e+04, 8.385e+04, 8.279e+04, 8.345e+04, 8.555e+04) |  |  |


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

- qemu: 4 MemTotal:        2019376 kB (x2); 4 MemTotal:        2019380 kB (x3)
- soft: 4 MemTotal:        2019568 kB (x3); 4 MemTotal:        2019572 kB (x2)

**Guest: renderer**

- qemu: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)
- soft: SkiaVK Backend (Ganesh); Vulkan 1.3.0 (llvmpipe (LLVM 22.1.8, 256 bits) (0x00000000)); debug.renderengine.backend=skiavkthreaded; ro.hardware.egl=angle; ro.hardware.vulkan=ranchu (x5)

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28 copies = 8e9917b36b86864af40f7126645dbec59caa2483

**The host**: 20 boots, all behind the quiet gate, 11 of them after a wait; most steal in one: 0.75 % of the CPU time (boot-qemu-1-first). Each boot is in boots.tsv.

**The host's memory**: not the same all through, or too little, in boot-soft-3-try4-first (3939 to 8035 MB, at least 425 available)

**Thrown away for steal**, over 1.0 % in a boot (cells, not boots): qemu 1, soft 3

- round 2, qemu, try 1: 1.72 %, 0.39 %
- round 3, soft, try 1: 1.74 %, 0.14 %
- round 3, soft, try 2: 1.36 %, 0.03 %
- round 3, soft, try 3: 1.79 %, 0.02 %

**What didn't work**

- nothing

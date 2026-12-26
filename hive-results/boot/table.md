## boot, 3 rounds, on Intel(R) Xeon(R) Processor @ 3.60GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | qemu | soft | soft-copies | soft / qemu |  | soft-copies / soft |  |
|---|---|---|---|---|---|---|---|
| first boot, s | 271 (245.9, 271, 278.3) | 209.1 (209.1, 248, 187.7) | 213.3 (213.3, 216.2, 184.8) | 0.77 | too noisy | 1.02 | too noisy |
| first boot, host CPU seconds | 617.8 (521, 617.8, 665.8) | 405.7 (396.7, 522.3, 405.7) | 451.8 (451.8, 461.4, 401.6) | 0.66 | level or not shown | 1.11 | level or not shown |
| second boot, s | 122.4 (107.8, 122.4, 129.4) | 82.89 (77.77, 91.52, 82.89) | 86.5 (86.5, 89.73, 76.15) | 0.68 | **better** | 1.04 | level or not shown |
| second boot, host CPU seconds | 323.6 (262, 323.6, 340.8) | 205.6 (196.2, 218.8, 205.6) | 217 (217, 222.7, 198.1) | 0.64 | **better** | 1.06 | level or not shown |
| host CPU 60 to 120 s after a boot, cores | 1.229 (0.7036, 1.229, 1.755) | 0.2401 (0.2401, 0.2319, 0.2561) | 0.2588 (1.778, 0.2363, 0.2588) | 0.20 | too noisy | 1.08 | too noisy |
| idle: host CPU 240 to 300 s after a boot, cores | 0.3975 (0.3975, 0.4078, 0.3904) | 0.2226 (0.2078, 0.2269, 0.2226) | 0.1945 (0.1945, 0.2338, 0.1893) | 0.56 | **better** | 0.87 | level or not shown |
| memory: proportional set of all processes, MB | 3367 (3410, 3343, 3367) | 2661 (2679, 2654, 2661) | 2699 (2670, 2699, 2704) | 0.79 | **better** | 1.01 | level or not shown |
| *Only to explain:* | | | | | | | |
| first boot, to the launcher, s | 310.9 (273.2, 310.9, 318) | 225.7 (225.7, 276, 209) | 236.6 (236.6, 242.2, 215.7) | 0.73 |  | 1.05 |  |
| to stop, s | 10.43 (10.43, 10.49, 10.43) | 0.1249 (0.1249, 0.1985, 0.124) | 0.1258 (0.1472, 0.1202, 0.1258) | 0.01 |  | 1.01 |  |
| second boot, to the launcher, s | 153.4 (128.4, 153.4, 157.3) | 99.34 (92.81, 107, 99.34) | 106.3 (120.7, 106.3, 94.88) | 0.65 |  | 1.07 |  |
| memory: sum of the peaks of the resident sets, MB | 3437 (3486, 3413, 3437) | 2937 (2952, 2929, 2937) | 2971 (2939, 2971, 2978) | 0.85 |  | 1.01 |  |
| the host's own other guests took, s of CPU | 16.87 (0.42, 16.87, 21.49) | 10.66 (1.13, 36.69, 10.66) | 54.48 (169.8, 54.48, 6.08) | 0.63 |  | 5.11 |  |
| all vCPUs' counters at the end of first: blocks, thousands | none | 7213 (7358, 7213, 7198) | 7241 (7122, 7241, 7448) |  |  | 1.00 |  |
| all vCPUs' counters at the end of first: lookups, thousands | none | 4.479e+04 (4.479e+04, 5.3e+04, 4.476e+04) | 4.694e+04 (4.184e+04, 5.126e+04, 4.694e+04) |  |  | 1.05 |  |
| all vCPUs' counters at the end of first: entries, thousands | none | 8.675e+04 (8.675e+04, 9.731e+04, 8.529e+04) | 9.085e+04 (8.489e+04, 9.479e+04, 9.085e+04) |  |  | 1.05 |  |
| all vCPUs' counters at the end of econd: blocks, thousands | none | 6166 (6166, 6140, 6168) | 6206 (6210, 6195, 6206) |  |  | 1.01 |  |
| all vCPUs' counters at the end of econd: lookups, thousands | none | 4.33e+04 (4.311e+04, 5.098e+04, 4.33e+04) | 5.499e+04 (8.528e+04, 5.499e+04, 4.42e+04) |  |  | 1.27 |  |
| all vCPUs' counters at the end of econd: entries, thousands | none | 8.644e+04 (8.644e+04, 9.302e+04, 8.621e+04) | 9.882e+04 (1.295e+05, 9.882e+04, 8.703e+04) |  |  | 1.14 |  |
| all vCPUs' counters at the end of first: copied, thousands | none | none | 3644 (3631, 3644, 3682) |  |  |  |  |
| all vCPUs' counters at the end of econd: copied, thousands | none | none | 2462 (2453, 2463, 2462) |  |  |  |  |


**Host: renderer**

- qemu: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x6)
- soft: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x6)
- soft-copies: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x6)

**The guest's CPU, as emu says**

- qemu: emu: software mode: QEMU 11.1 at /workspaces/x86-hive/sdk/simee/qemu/simee-2026.12.24.1/bin/qemu-system-x86_64, guest CPU on TCG (-accel off); /dev/kvm: No such file or directory, 0 KVM files held (x6)
- soft: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x6)
- soft-copies: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x6)

**emu's trouble**

- qemu: emu: /workspaces/x86-hive/sdk/simee/qemu/simee-#.12.24.1/bin/qemu-system-x86_64 -nodefaults -no-user-config -display none -M pc,memory-backend=mem -accel tcg,th (x6); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-as.sock","type":"unix"},"x-no-posted-writes":true}: war (x6); emu: qemu: qemu-system-x86_64: -device {"driver":"vfio-user-pci","socket":{"path":"/tmp/simee-#/goldfish-pipe.sock","type":"unix"},"x-no-posted-writes":true,"ad (x6); emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x6)
- soft: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x6)
- soft-copies: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x6)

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
- soft: 4 MemTotal:        2019568 kB (x2); 4 MemTotal:        2019572 kB
- soft-copies: 4 MemTotal:        2019576 kB; 4 MemTotal:        2019572 kB; 4 MemTotal:        2019580 kB

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28 copies = 8e9917b36b86864af40f7126645dbec59caa2483

**The host**: 18 boots, all behind the quiet gate, 10 of them after a wait; most steal in one: 10.92 % of the CPU time (boot-soft-copies-1-second). Each boot is in boots.tsv.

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

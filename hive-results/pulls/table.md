## pulls, 8 rounds, on Intel(R) Xeon(R) Processor @ 3.60GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | soft | soft-copies | soft-copies / soft |  |
|---|---|---|---|---|
| adb push, MiB/s, median of 40 in a boot | 60.4 (67.44, 61.02, 70.97, 58.33, 39.37, 59.77, 53.04, 71.91) | 63.71 (59.56, 57.3, 71.51, 70.48, 64.81, 62.61, 53.66, 73.1) | 1.05 | too noisy |
| adb pull, MiB/s, median of 40 in a boot | 109 (103.2, 108.5, 101, 110.6, 103.6, 109.7, 109.4, 130.4) | 103 (98.07, 88.49, 99.63, 100.3, 108.9, 105.6, 108.5, 118.8) | 0.94 | level or not shown |
| *Only to explain:* | | | | |
| from a completed boot until it uses less than a core, s | 145.9 (146, 150.9, 171, 155.9, 145.8, 135.9, 125.8, 120.6) | 135.8 (171, 211.2, 120.9, 140.8, 120.9, 130.8, 165.9, 130.8) | 0.93 |  |
| the guest's clock against the host's, % | 99.99 (100.1, 99.93, 100, 100, 99.98, 100.3, 99.54, 99.83) | 99.89 (99.69, 99.77, 100, 99.95, 99.93, 99.84, 99.97, 99.85) | 1.00 |  |
| the host's own other guests took, s of CPU | 19.36 (25.9, 32.19, 33.02, 12.82, 50.73, 1.28, 2.78, 0.31) | 9.065 (33.53, 37.39, 0.4, 2.87, 0.48, 15.26, 48.68, 0.79) | 0.47 |  |
| to stop, s | 0.1924 (0.117, 0.2174, 0.2174, 0.1177, 0.2703, 0.1674, 0.1167, 0.2681) | 0.1673 (0.1172, 0.1192, 0.2726, 0.2672, 0.1671, 0.1676, 0.167, 0.2173) | 0.87 |  |
| all vCPUs' counters at the end of oft-1: blocks, thousands | 6180 (6180) | none |  |  |
| all vCPUs' counters at the end of oft-1: lookups, thousands | 5.713e+04 (5.713e+04) | none |  |  |
| all vCPUs' counters at the end of oft-1: entries, thousands | 1.261e+05 (1.261e+05) | none |  |  |
| all vCPUs' counters at the end of ies-1: blocks, thousands | none | 6182 (6182) |  |  |
| all vCPUs' counters at the end of ies-1: copied, thousands | none | 2438 (2438) |  |  |
| all vCPUs' counters at the end of ies-1: lookups, thousands | none | 5.851e+04 (5.851e+04) |  |  |
| all vCPUs' counters at the end of ies-1: entries, thousands | none | 1.277e+05 (1.277e+05) |  |  |
| all vCPUs' counters at the end of ies-2: blocks, thousands | none | 6185 (6185) |  |  |
| all vCPUs' counters at the end of ies-2: copied, thousands | none | 2447 (2447) |  |  |
| all vCPUs' counters at the end of ies-2: lookups, thousands | none | 5.856e+04 (5.856e+04) |  |  |
| all vCPUs' counters at the end of ies-2: entries, thousands | none | 1.313e+05 (1.313e+05) |  |  |
| all vCPUs' counters at the end of oft-2: blocks, thousands | 6149 (6149) | none |  |  |
| all vCPUs' counters at the end of oft-2: lookups, thousands | 6.422e+04 (6.422e+04) | none |  |  |
| all vCPUs' counters at the end of oft-2: entries, thousands | 1.331e+05 (1.331e+05) | none |  |  |
| all vCPUs' counters at the end of oft-3: blocks, thousands | 6160 (6160) | none |  |  |
| all vCPUs' counters at the end of oft-3: lookups, thousands | 5.603e+04 (5.603e+04) | none |  |  |
| all vCPUs' counters at the end of oft-3: entries, thousands | 1.244e+05 (1.244e+05) | none |  |  |
| all vCPUs' counters at the end of ies-3: blocks, thousands | none | 6161 (6161) |  |  |
| all vCPUs' counters at the end of ies-3: copied, thousands | none | 2443 (2443) |  |  |
| all vCPUs' counters at the end of ies-3: lookups, thousands | none | 5.524e+04 (5.524e+04) |  |  |
| all vCPUs' counters at the end of ies-3: entries, thousands | none | 1.209e+05 (1.209e+05) |  |  |
| all vCPUs' counters at the end of ies-4: blocks, thousands | none | 6170 (6170) |  |  |
| all vCPUs' counters at the end of ies-4: copied, thousands | none | 2450 (2450) |  |  |
| all vCPUs' counters at the end of ies-4: lookups, thousands | none | 5.544e+04 (5.544e+04) |  |  |
| all vCPUs' counters at the end of ies-4: entries, thousands | none | 1.217e+05 (1.217e+05) |  |  |
| all vCPUs' counters at the end of oft-4: blocks, thousands | 6169 (6169) | none |  |  |
| all vCPUs' counters at the end of oft-4: lookups, thousands | 5.771e+04 (5.771e+04) | none |  |  |
| all vCPUs' counters at the end of oft-4: entries, thousands | 1.265e+05 (1.265e+05) | none |  |  |
| all vCPUs' counters at the end of oft-5: blocks, thousands | 6178 (6178) | none |  |  |
| all vCPUs' counters at the end of oft-5: lookups, thousands | 5.627e+04 (5.627e+04) | none |  |  |
| all vCPUs' counters at the end of oft-5: entries, thousands | 1.257e+05 (1.257e+05) | none |  |  |
| all vCPUs' counters at the end of ies-5: blocks, thousands | none | 6158 (6158) |  |  |
| all vCPUs' counters at the end of ies-5: copied, thousands | none | 2439 (2439) |  |  |
| all vCPUs' counters at the end of ies-5: lookups, thousands | none | 5.567e+04 (5.567e+04) |  |  |
| all vCPUs' counters at the end of ies-5: entries, thousands | none | 1.211e+05 (1.211e+05) |  |  |
| all vCPUs' counters at the end of ies-6: blocks, thousands | none | 6156 (6156) |  |  |
| all vCPUs' counters at the end of ies-6: copied, thousands | none | 2439 (2439) |  |  |
| all vCPUs' counters at the end of ies-6: lookups, thousands | none | 5.728e+04 (5.728e+04) |  |  |
| all vCPUs' counters at the end of ies-6: entries, thousands | none | 1.25e+05 (1.25e+05) |  |  |
| all vCPUs' counters at the end of oft-6: blocks, thousands | 6174 (6174) | none |  |  |
| all vCPUs' counters at the end of oft-6: lookups, thousands | 5.463e+04 (5.463e+04) | none |  |  |
| all vCPUs' counters at the end of oft-6: entries, thousands | 1.211e+05 (1.211e+05) | none |  |  |
| all vCPUs' counters at the end of oft-7: blocks, thousands | 6183 (6183) | none |  |  |
| all vCPUs' counters at the end of oft-7: lookups, thousands | 5.361e+04 (5.361e+04) | none |  |  |
| all vCPUs' counters at the end of oft-7: entries, thousands | 1.193e+05 (1.193e+05) | none |  |  |
| all vCPUs' counters at the end of ies-7: blocks, thousands | none | 6165 (6165) |  |  |
| all vCPUs' counters at the end of ies-7: copied, thousands | none | 2439 (2439) |  |  |
| all vCPUs' counters at the end of ies-7: lookups, thousands | none | 5.851e+04 (5.851e+04) |  |  |
| all vCPUs' counters at the end of ies-7: entries, thousands | none | 1.293e+05 (1.293e+05) |  |  |
| all vCPUs' counters at the end of ies-8: blocks, thousands | none | 6160 (6160) |  |  |
| all vCPUs' counters at the end of ies-8: copied, thousands | none | 2443 (2443) |  |  |
| all vCPUs' counters at the end of ies-8: lookups, thousands | none | 5.912e+04 (5.912e+04) |  |  |
| all vCPUs' counters at the end of ies-8: entries, thousands | none | 1.25e+05 (1.25e+05) |  |  |
| all vCPUs' counters at the end of oft-8: blocks, thousands | 6141 (6141) | none |  |  |
| all vCPUs' counters at the end of oft-8: lookups, thousands | 5.573e+04 (5.573e+04) | none |  |  |
| all vCPUs' counters at the end of oft-8: entries, thousands | 1.232e+05 (1.232e+05) | none |  |  |


**Host: renderer**

- soft: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x8)
- soft-copies: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x8)

**The guest's CPU, as emu says**

- soft: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x8)
- soft-copies: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x8)

**Guest: clock source**

- soft: tsc (x8)
- soft-copies: tsc (x8)

**Guest: ro.hw_timeout_multiplier**

- soft: 10 (x8)
- soft-copies: 10 (x8)

**Guest: CPU flags**

- soft: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x8)
- soft-copies: fpu de pse tsc msr pae cx8 apic sep pge cmov pat clflush mmx fxsr sse sse2 syscall nx pdpe1gb rdtscp lm constant_tsc rep_good nopl xtopology nonstop_tsc cpuid tsc_known_freq pni ssse3 cx16 pcid sse4_1 sse4_2 x2apic popcnt tsc_deadline_timer rdrand hypervisor lahf_lm ibrs ibpb ibrs_enhanced fsgsbase smep erms invpcid rdseed smap arat fsrm arch_capabilities (x8)

**Guest: CPUs, memory**

- soft: 1 MemTotal:        2020268 kB (x7); 1 MemTotal:        2020264 kB
- soft-copies: 1 MemTotal:        2020264 kB; 1 MemTotal:        2020268 kB (x7)

**emu's trouble**

- soft: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x8)
- soft-copies: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x8)

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28 copies = 8e9917b36b86864af40f7126645dbec59caa2483

**The host**: 16 boots, all behind the quiet gate, 1 of them after a wait; most steal in one: 2.60 % of the CPU time (pulls-soft-5). Each boot is in boots.tsv.

**What didn't work**

- round 1, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 1, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 2, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 2, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 3, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 3, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 4, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 4, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 5, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 5, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 6, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 6, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 7, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 7, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 8, soft-copies, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 
- round 8, soft, asking the guest: RuntimeError: adb shell dumpsys SurfaceFlinger | grep -m1 -i 'GLES:': exit 1: 

## check, 3 rounds, on Intel(R) Xeon(R) Processor @ 3.60GHz, 4 CPUs

Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, `soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before the first run (the top of .github/x86-use.py).

| | soft-base | soft-links | soft-links / soft-base |  |
|---|---|---|---|---|
| first boot, s | 3792 (4091, 3632, 3792) | 714.9 (714.9, 737.4, 662.7) | 0.19 | **better** |
| first boot, host CPU seconds | 1.018e+04 (1.122e+04, 9391, 1.018e+04) | 1531 (1638, 1531, 1403) | 0.15 | **better** |
| *Only to explain:* | | | | |
| to stop, s | 0.1751 (0.1746, 0.2191, 0.1751) | 0.1248 (0.1684, 0.118, 0.1248) | 0.71 |  |
| all vCPUs' counters at the end of first: blocks, thousands | 6205 (6248, 6191, 6205) | 6235 (6236, 6235, 6185) | 1.00 |  |
| all vCPUs' counters at the end of first: copied, thousands | 3455 (3472, 3452, 3455) | 3471 (3471, 3472, 3463) | 1.00 |  |
| all vCPUs' counters at the end of first: lookups, thousands | 2.217e+07 (2.283e+07, 2.164e+07, 2.217e+07) | 2.97e+06 (2.638e+06, 3.262e+06, 2.97e+06) | 0.13 |  |
| all vCPUs' counters at the end of first: entries, thousands | 2.21e+07 (2.273e+07, 2.158e+07, 2.21e+07) | 3.006e+06 (2.676e+06, 3.3e+06, 3.006e+06) | 0.14 |  |
| counted: checked, thousands | 3.143e+04 (3.215e+04, 3.143e+04, 3.135e+04) | 2.964e+04 (2.964e+04, 2.969e+04, 2.942e+04) | 0.94 |  |
| counted: checked_in_part, thousands | 3.832 (3.853, 3.812, 3.832) | 3.649 (3.649, 3.632, 3.65) | 0.95 |  |
| counted: rechecked, thousands | 0.47 (0.47, 0.48, 0.462) | 0.481 (0.496, 0.481, 0.481) | 1.02 |  |
| counted: blocks, thousands | 6205 (6248, 6191, 6205) | 6235 (6236, 6235, 6185) | 1.00 |  |
| counted: copied, thousands | 3455 (3472, 3452, 3455) | 3471 (3471, 3472, 3463) | 1.00 |  |
| counted: entries, thousands | 2.21e+07 (2.273e+07, 2.158e+07, 2.21e+07) | 3.006e+06 (2.676e+06, 3.3e+06, 3.006e+06) | 0.14 |  |
| counted: evictions, thousands | 0.12 (0.121, 0.12, 0.12) | 0.121 (0.121, 0.121, 0.12) | 1.01 |  |
| runs compared, for each block made | 5.076 (5.147, 5.076, 5.052) | 4.756 (4.753, 4.761, 4.756) | 0.94 |  |
| runs compared only in part, % of them | 0.01213 (0.01198, 0.01213, 0.01222) | 0.01231 (0.01231, 0.01224, 0.01241) | 1.01 |  |
| counted: unlinked, thousands | none | 2.901e+06 (2.567e+06, 3.193e+06, 2.901e+06) |  |  |


**Host: renderer**

- soft-base: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x3)
- soft-links: emu: gfxstream renderer from /workspaces/x86-hive/sdk/simee/renderer-fork/simee-2026.12.27/lib64 (x3)

**The guest's CPU, as emu says**

- soft-base: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x3)
- soft-links: emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held (x3)

**emu's trouble**

- soft-base: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x3)
- soft-links: emu: bluetooth: unsupported HCI command 0xfd53 (answered Unknown HCI Command) (x3)

**The disk of the second boots**

- all: made by one first boot of `soft` (emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board; /dev/kvm: No such file or directory, 0 KVM files held), with the apps installed and started once; every arm's second boot starts from a copy of it

**The builds**

- all: soft = a6bcd51aa656abdc0f31546b9cd8162cb3f66b28 copies = 8e9917b36b86864af40f7126645dbec59caa2483 base = 8e9917b36b86864af40f7126645dbec59caa2483 links = e1d094382222d6a7fded0c8a483ea89495746d6a

**The host**: 6 boots, all behind the quiet gate, 6 of them after a wait; most steal in one: 0.39 % of the CPU time (check-soft-links-1-first). Each boot is in boots.tsv.

**The host's memory**: not the same all through, or too little, in check-soft-base-1-first (16227 to 8035 MB, at least 3281 available); check-soft-base-2-first (8035 to 8035 MB, at least 606 available); check-soft-base-3-first (8035 to 8035 MB, at least 550 available)

**What didn't work**

- nothing

COMPARED soft-links with soft-base: the time of a boot is 0.189 of it (better); runs compared for each block made: 0.937 of it; compared only in part: +0.000 points; runs compared in all: 0.943 of it; mismatches: 0: FAILS

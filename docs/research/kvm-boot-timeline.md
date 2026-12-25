# Where a warm boot's time goes on KVM (#4811)

A warm boot of API 36 `default` on simee's own x86_64 board and on the QEMU board, step by step, measured
2026-12-25. Summary: our board completes the boot in **11.2 s against 20.0**, and it is ahead at every step.
Unpacking the kernel isn't worth caching: it costs at most about 80 ms.

One hosted GitHub runner (4 CPUs, KVM itself in a VM), 4 vCPUs, the boards taking turns, 8 boots each. It isn't a
quiet host, so this is not a [benchmark](../benchmarks.md). Times are the host's, after launch, when emu printed
the step's line; medians, with the lowest and highest.

| Step | Our board, ms | QEMU board, ms |
|---|---|---|
| The kernel's first line | 169 (163 to 182) | 593 (580 to 604) |
| The kernel is done, `/init` runs | 997 (925 to 1,019) | 1,965 (1,934 to 1,985) |
| Second-stage init | 3,278 (3,198 to 3,313) | 4,401 (4,388 to 4,419) |
| zygote starts | 6,313 (6,280 to 6,380) | 9,382 (9,286 to 9,447) |
| The boot animation starts | 6,924 (6,863 to 6,985) | 10,444 (10,317 to 10,575) |
| Boot completed | 11,178 (11,063 to 11,385) | 20,045 (19,647 to 20,686) |

- **Before the kernel says anything**, QEMU takes 0.42 s longer. That time wasn't split further.
- **Most of the 8.9 s is in Android**, 5.3 s of it after the boot animation starts. [Page size](kvm-memory-idle.md)
  explains much of it: QEMU's guest RAM gets no huge pages on these hosts.

## The kernel's unpacking

The image's kernel is compressed and unpacks itself on every boot. In 8 other boots of our board, the guest's clock
read 64 to 110 ms (median 80) when the unpacked kernel first set it up. The clock starts with the VM, so that also
covers the rest of machine setup, and unpacking takes less. A cached unpacked kernel, which arm64 has
(`kernel_cache`), could save under 1% of the boot here, for a second copy of the kernel per image and doing its
address randomization ourselves. It isn't built.

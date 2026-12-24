# uemulator next to simee's patched QEMU

Question (#4828): can an existing Rust x86-64 emulator boot Android faster than simee's patched QEMU
on a host without KVM? [uemulator](https://github.com/edera-dev/uemulator) is the closest fit.

**Yes. It boots API 36 to zygote in 12.4 s against QEMU's 21.8 s, 1.76 times as fast,** over the 1.5
times #4828 set as worth going on for. Every boot finished on both. Whether simee should use it, or
write its own translator, is #4829's decision; this page only has the numbers and what they leave out.

## Result

2026-12-24, one GitHub-hosted `ubuntu-24.04` runner (4 vCPUs of a Xeon 6975P-C, a shared VM), API 36
`default` x86_64 (`x86_64-36_r02`), 4 vCPUs, 2 GB, no GPU, no KVM. Medians of 3 counted boots, taking
turns, after one uncounted first boot each.

| | QEMU `simee-2026.12.24` | uemulator `e55bef88ee90` | uemulator is |
|---|---|---|---|
| Launch to a root shell on ttyS0 | 8.3 s | 5.2 s | 1.60 times as fast |
| Launch to zygote, guest's clock | 21.8 s (21.4 to 22.5) | 12.4 s (12.1 to 13.1) | 1.76 times as fast |
| Launch to zygote seen, host's clock | 22.7 s | 13.6 s | 1.67 times as fast |
| First boot to zygote (one each) | 49.1 s | 28.7 s | 1.71 times as fast |
| Shell loop, 100,000 steps | 5.85 s | 1.41 s | 4.1 times as fast |
| 4 md5sums at once | 0.82 s | 0.63 s | 1.30 times as fast |
| Emulator's peak memory | 1,117 MB | 1,574 MB | 41 % larger |

These are comparisons inside one job, not numbers for `docs/benchmarks.md`: the runner is a shared VM
and didn't pass the quiet-host gate.

## What this doesn't show

- **A whole boot.** Neither guest had a GPU, so Android stopped short of `sys.boot_completed`, with its
  graphics services crashing and restarting on both (tombstones grew on every boot of each). Nothing
  here says how uemulator does with a renderer's shared memory, a launcher or an app.
- **Correctness.** The kernels logged no fault on either: the lines the script's count of `WARNING`
  and `BUG` matched are a config notice, and on uemulator two notices about CPU mitigations. That is one image and
  about a minute of uptime, not a test of the translator.
- **Other hosts.** One Intel model with AVX-512. No AMD, no arm64 host.
- **Devices.** simee's devices reach QEMU over vfio-user (docs/android.md "Software mode"). uemulator
  has its own virtio devices, and the harness used only its disks and consoles.

uemulator is GPL-2.0. The test ran it as a separate program and copies none of it; linking or porting it
into simee, which is Apache-2.0, isn't possible.

## How it was run

`.github/workflows/uemulator-boot.yml` builds uemulator at the commit above, fetches the QEMU release
`crates/emu-sdk/qemu-pin.txt` pins and the system image (SHA-256 and SHA-1 checked), then runs:

```bash
python3 docs/research/uemulator/boot-bench.py <sysdir> <workdir> --qemu <qemu-system-x86_64> --uemulator <uemulator>
```

`boot-bench.py` gives both the same kernel, ramdisk and kernel command line, the disks at the PCI
addresses the image's fstab names, and the clock software mode gives a guest (the TSC, on a host whose
TSC is steady). QEMU's other arguments are `scripts/tcg-bench.py`'s, which follow
`crates/emu-vmm/src/soft.rs`; the console is each emulator's stdio.

The run is https://github.com/auto-mobile-oss/simee/actions/runs/51609608964. Its `uemulator-boot`
artifact has every boot's console log, the host's `lscpu` and the rows behind the table, until GitHub
expires it. The counted boots:

| Boot | Emulator | Shell | Zygote | Loop | md5 | Peak memory |
|---|---|---|---|---|---|---|
| 1 | QEMU | 8.3 s | 22.5 s | 5.84 s | 0.82 s | 1,117 MB |
| 1 | uemulator | 5.3 s | 13.1 s | 1.50 s | 0.63 s | 1,572 MB |
| 2 | uemulator | 5.2 s | 12.4 s | 1.38 s | 0.64 s | 1,574 MB |
| 2 | QEMU | 8.3 s | 21.4 s | 6.04 s | 0.83 s | 1,121 MB |
| 3 | QEMU | 8.3 s | 21.8 s | 5.85 s | 0.79 s | 1,098 MB |
| 3 | uemulator | 5.2 s | 12.1 s | 1.41 s | 0.62 s | 1,585 MB |

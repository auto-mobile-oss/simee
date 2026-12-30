# The 2 s wait in Android's first stage (#4826)

On x86_64 images of API 31 and later, the first stage of `/init` waits twice, 1 s each time, for `/dev/block/by-name/system`. That is
how libfs_avb looks for the system partition's vbmeta (once for its footer, once for the vbmeta itself). These images have `system`
inside `super`, so the link never comes, and init then reads the same data from the logical partition. The SDK emulator waits too:
version 37.3.10 did in 3 of 3 boots of API 36.

The question was whether the link, or a way around the wait, can come from outside, with nothing of the guest changed. **It can't.**
What works from outside adds a file to the guest's ramdisk and leaves a partition behind that no stock device has. So emu changes two
bytes of `/init` in memory instead ([what and how to turn it off](../android.md#what-emu-changes-in-the-android-image)).

## Why a disk alone isn't enough

The first stage makes links only for partitions it is looking for: those that its fstab names as not logical, `super`, and the vbmeta
partitions. `system` is in the fstab as logical, so a partition of that name is passed over. Second-stage ueventd has no such list. It
makes the link later, and it stays.

## What was tried

Real boots of the `default` images on GitHub runners, 2026-12-25. "Waits" counts init's `Device path not found` messages. The wait-free
ones all ended with the same root digest, dm-verity tables and mounts as an untouched boot.

| Try | Changes in the guest | Waits | API levels booted |
|---|---|---|---|
| A partition `system` with the real footer and vbmeta, on the metadata disk | No file | 2 | 36, 37.0 |
| The same and `androidboot.partition_map`, which names it `system` | No file | 2 | 36, 37.0 |
| The same and a device tree from the board (QEMU's `-dtb`) that carries an fstab, or that lists `system` as a vbmeta partition | No file | 2 | 36, 37.0 |
| The same and an added device tree directory (`androidboot.android_dt_dir`) that lists `system` | Adds files | 2 | 36, 37.0 |
| The same, listed as `./system`, and a partition map to that name | Adds files | **0** | 36, 37.0 |
| The same and an added fstab (`androidboot.fstab_suffix`) with a line for `system` that isn't logical | Adds a file | **0** | 36, 37.0 |
| A partition table entry `system` over the real bytes inside `super`, and an added `/vendor/etc/fstab.ranchu` | Adds a file | **0** | 31, 34, 36, 37.0 |

- **The board's device tree** never reaches Android: `/proc/device-tree` was an empty root on both images.
- **`./system`** gets past the list because the first stage doesn't clean the names in a partition map. API 31 has no partition maps.
- **The last row is the cleanest.** It needs no boot property: `getprop` and the bootconfig stay as they were, on KVM and on simee's own
  CPU, on all four API levels. `/vendor` covers the added file once it is mounted. What stays is `/dev/block/vda3` and a
  `by-name/system` link to it.

## Why the last row wasn't taken

- It changes the guest as well: a file in the ramdisk, and for good a partition and a link that the stock board doesn't have. The
  two bytes in `/init` leave nothing behind.
- The added fstab is a copy of the image's own with one more line. It has to be made again for every image, and a mistake in it changes
  what gets mounted.
- Verification would stay honest. The vbmeta is signed, and its root digest is applied to the real `system`. The entry points at the
  real bytes, so it follows an updated image if emu computes it on each boot. A disk with a copy of the vbmeta would go stale and stop
  the boot at the dm-verity check.

Not tried: guest time that jumps over the wait, and unplugging a disk after the first stage. Turning verification off was ruled out.

## Before and after

API 36 with `/init` as shipped and with the two bytes changed, taking turns, 3 boots each. One hosted GitHub runner (AMD EPYC 7763,
4 CPUs, KVM itself in a VM), 4 vCPUs, no kernel log on the console. It isn't a quiet host, so this is not a
[benchmark](../benchmarks.md). Seconds; medians, with the lowest and highest. The first stage is the guest's own count
(`ro.boottime.init.first_stage`), the rest is the host's, from launch.

| Guest CPU | `/init` | First stage | zygote starts | Boot completed |
|---|---|---|---|---|
| KVM | as shipped | 2.13 (2.13 to 2.15) | 5.63 (5.53 to 5.93) | 9.90 (9.79 to 10.41) |
| KVM | changed | 0.22 (0.22 to 0.23) | 3.82 (3.82 to 3.88) | 8.17 (8.03 to 8.22) |
| simee's own CPU | as shipped | 2.57 (2.55 to 2.57) | 29.46 (28.66 to 29.72) | 72.34 (72.04 to 72.40) |
| simee's own CPU | changed | 0.66 (0.64 to 0.69) | 26.74 (26.45 to 27.81) | 70.68 (70.23 to 71.99) |
| QEMU without KVM | as shipped | 3.18 (3.15 to 3.20) | 35.00 (33.83 to 35.66) | 86.87 (86.72 to 86.97) |
| QEMU without KVM | changed | 1.25 (1.23 to 1.32) | 32.14 (31.59 to 32.93) | 84.80 (83.99 to 84.81) |

The first stage is 1.9 s shorter on each, and the whole boot 1.7 to 2.1 s. simee's own CPU was measured on the development branch of
that CPU (`work/x86-next`), as `emu` on main doesn't run it yet.

The running guest is the same either way. On API 31, 34, 36 and 37.0, on KVM and on simee's own CPU, these didn't differ after boot: the
mounts, `ls -l /dev/block/by-name`, the dm-verity tables, the bootconfig with the vbmeta digest, the dm-verity mode (`enforcing`) and the
hash of the running init. The images don't set `ro.boot.verifiedbootstate`, either way.

`getprop` differed only in what changes while Android runs: services starting or stopping, a few values that a slow boot sets late (two
untouched boots differ in those too), and on API 31 and 34 counters of service restarts. Those two were compared without graphics, once
zygote ran. They didn't finish booting on Linux then (they do since #6013), and their services kept restarting.

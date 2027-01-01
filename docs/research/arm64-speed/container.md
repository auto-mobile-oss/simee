# Android in simee's container on arm64 Linux, measured

Lane of the arm64 speed campaign ([#210](https://github.com/auto-mobile-oss/simee/issues/210)): a host whose kernel has
binder needs no CPU emulated at all. `-backend container` runs Android 15's userspace natively on the host's kernel.
This file holds what was measured on GitHub's hosted `ubuntu-24.04-arm` runners (shared machines: **not publishable**,
so none of it is in `docs/benchmarks.md` or the README), which hosts have binder, what the container lacks and how its
isolation differs from a VM's.

Every measurement here is `scripts/container-bench.sh`, run by `.github/workflows/container-bench.yml`; its app part is
`scripts/soft-arm-apps.sh`, the script the software CPU's numbers in
[arm64-translator.md](../arm64-translator.md#apps-after-the-boot-6235) come from.

## 1. Which hosts have binder

"Step" is what a user does once. The probe (`emu -backend container -accel-check`) prints the step for the host it runs on.

| Host | Binder | Evidence |
| --- | --- | --- |
| GitHub `ubuntu-24.04-arm` (Azure image, kernel 7.0.0-1020-azure) | **Yes, one `modprobe`.** `CONFIG_ANDROID_BINDER_IPC=m`, `CONFIG_ANDROID_BINDERFS=m`, `CONFIG_ANDROID_BINDER_DEVICES=""`; `binder_linux.ko.zst` is in the image's own modules (no `linux-modules-extra` install was needed on this image) | measured: `host-steps.txt` of run 53094381222 on two runners (Neoverse-N2 and Neoverse-V3): `sudo modprobe binder_linux devices=binder,hwbinder,vndbinder`, then `nodev binder` in `/proc/filesystems` |
| Ubuntu 24.04 arm64 on another kernel flavour (`generic`, cloud flavours) | Yes after `apt install linux-modules-extra-$(uname -r)` and the same `modprobe` | the Lima spike on #210 (6.8.0-147-generic, Apple M3 guest); Ubuntu ships `binder_linux` in its `linux-modules-extra` packages ([contents search](https://packages.ubuntu.com/search?searchon=contents&keywords=binder_linux.ko&mode=filename&suite=noble&arch=arm64)); not re-run on each cloud flavour (AWS, Oracle, GCP) here |
| AWS Graviton, Oracle Ampere A1, GCP Axion with Ubuntu | Expected yes, same step | inferred from the Ubuntu rows: their kernels are Ubuntu's; not booted here |
| Amazon Linux on Graviton | Only with the `redroid-modules` DKMS package (needs `kernel-devel`) | cited from #210's matrix ([redroid-modules](https://github.com/remote-android/redroid-modules)); not run |
| Raspberry Pi OS (Pi 5) | Reported to have binder built in (`CONFIG_ANDROID_BINDER_IPC=y`), but its default kernel has **16 KiB pages** and lacks `CONFIG_PSI`; the Android images need 4 KiB pages, so `kernel8.img` (4 KiB) is needed | cited: [waydroid#1171](https://github.com/waydroid/waydroid/issues/1171), which reports binder failing on a Pi 5 with kernel 6.1.0-rpi6-rpi-v8; not run |
| Asahi (Fedora Asahi Remix) | Unknown; **16 KiB pages** make the image's 4 KiB binaries unrunnable without a 4 KiB-page kernel | cited: aurora-silicon packaging notes on [Waydroid needing a 4K userpage wrapper](https://github.com/aurora-silicon/alarm-aurora/pull/1102); not run |
| Docker Desktop, OrbStack, Colima on a Mac | No, or one-time in a Lima guest | #210's matrix |
| Hive's Firecracker VM (x86-64, 6.1.189) | No (no binder, no module loading) | `docs/android.md`'s probe |

Planning facts, cited: the C binder driver leaves mainline in Linux 7.4 and Rust Binder replaces it
([kernel Kconfig history](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/log/drivers/android/Kconfig)),
so on newer kernels `CONFIG_ANDROID_BINDER_IPC` can read "not set" while binderfs works; the probe test-mounts binderfs
and does not read the config, so it follows. The pinned image needs a 4 KiB page kernel.

Owner decision 2026-12-01 (#210): the container is used only where the kernel already has binderfs; no module shipping.
The step above is the user's.

## 3. Which backend is chosen, and what the user is told

`select.rs` orders KVM, container, software mode (`tcg` there), and every row of the order is a unit test over fake
hosts, including an aarch64 host with binder and no KVM (container) and one without binder (software mode, the probe's
reason in the answer). `emu` calls it only for an explicit `-backend container`: **nothing picks the container for a
user who didn't ask** (an AVD's own system image is not what the container runs, so a silent swap is not made; the owner
decision of 2026-11-27 stays open on that). What changed in this work is what a user is told: a boot of a virtual
machine on a host without usable KVM prints one line on stderr (`select::advice`). On a host with binder it names the
two commands that create and boot the container; on one without it names the first failing requirement with its fix
(for Ubuntu kernels, the `linux-modules-extra-<release>` package and the `modprobe` line) and how many more
`-backend container -accel-check` would list. Nothing is printed on KVM hosts or when the guest is not the host's
architecture (a container cannot run it).

## 4. What the container lacks against the emulator, on arm64

Stated as of this tree; each row is what `docs/android.md` says and what the boot check in `container-launch.yml` runs.

| Area | Emulator (KVM or software CPU) | Container |
| --- | --- | --- |
| System image | Any SDK image (API levels, `default`, `google_apis`, Play) | One: simee's pinned Redroid 15 (API 35, AOSP, no Google apps); the AVD's own image is not used. No Play Store, no Play images, no other API level |
| Kernel | The image's own Android kernel | The host's kernel (7.0 azure here); Android sees the host's processors and memory unless `-cores`/`-memory` limit them |
| Camera | Emulated and virtual-scene cameras | None: the camera app of the image exits at start (`FATAL EXCEPTION`, measured below) |
| Modem, sensors, audio, location | Emulated | simee's own HALs: radio (calls and SMS, no mobile data), sensors (virtual machine's list), audio and a mock location provider. Not the emulator's full set: no fingerprint reader, battery, thermal or Bluetooth (the Bluetooth stack aborts and restarts repeatedly, harmless noise) |
| Snapshots | Quick-boot and named snapshots | None. `avd snapshot` says so. A boot is cheap instead (below) |
| Graphics | gfxstream on a host GPU, or software | Software only (SwiftShader, or lavapipe with `-gpu lavapipe`); `-gpu host` says it is not there |
| Network shaping, app firewall, data usage | Yes | Android's per-app firewall and data usage do nothing (BPF programs never run); the shared NAT and the console's `network` work |
| Other | | Needs binder, user namespaces, systemd and cgroup v2; first use downloads the pinned image (about 700 MB) |

## 5. Isolation, stated neutrally

A virtual machine runs the guest's kernel behind the hypervisor's boundary: a guest kernel bug stays in the guest, and
the host's attack surface is the hypervisor and its devices. A container runs Android's processes on the host's kernel,
so the boundary is the kernel's own: every system call of every Android process, including apps the user installs,
reaches the host kernel. The intended property is that this stays unprivileged and unable to reach the host's files,
and it is built from the kernel's user namespace (container root maps to a subordinate id, never to the user or to
root), a mount namespace with an overlay as the only root, a private network namespace with adb published on loopback
only, and a control group with the memory and processor limits of `-memory` and `-cores`. A helper answers the few
calls Android's init makes that need privilege (mounting `/proc`, loop devices for APEXes, priorities) and is not a
security boundary itself (`docs/android.md`). Use the container for code the user trusts as much as any program run
under their account with a user namespace; use a virtual machine where a stronger boundary is wanted.

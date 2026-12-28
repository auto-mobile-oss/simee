# crates/emu-avd: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

`Env` (SDK/AVD paths), `Avd` (config, `profile()`), `NewAvd` (`for_profile`), running-instance advertisements (`Running`).

- `adbkey.rs` (the host's adb key in adb's directory, `ANDROID_USER_HOME` else `~/.android`: loaded, or made in adb's format (2048-bit PKCS#8 PEM, mode 0600, and `adbkey.pub`, 0644), and adbd's token signed as adb signs it; sim-android re-exports it)
- `balloon_driver.rs` (`-balloon`'s driver loaded without root (#2719): `virtio_balloon.ko` and what it needs read from the image's `system_dlkm` (else `vendor_dlkm`, else vendor's `/lib/modules`), and the archive appended after the ramdisk with first-stage init's module lists extended; also x86 `virtio-gpu.ko` (#4983, #5423) and `virtio_input.ko` (#5643), merged into the same archive)
- `bootconfig.rs` (Linux bootconfig: `androidboot.*` properties appended to the initrd, with its size, checksum and magic trailer)
- `bundle.rs` (AVDs as portable bundles (#170): a stopped AVD's simee disks, `config.ini` and `boot.prop` with no host path, its system image named by content)
- `cache.rs` (parsed `.ini` files remembered by (path, mtime, ctime, size, inode) so resolving a device doesn't re-read every AVD (#256))
- `clone.rs` (copy-on-write file clones (#203), the one way emu-avd copies a disk: `clonefile`, `FICLONE`, else a copy of the data extents only)
- `clone_copy.rs` (`clone_file` on Windows, which lacks the clone and hole-seeking calls: a plain copy with the same names and results)
- `debug_boot.rs` (`emu -debug-boot`: the matching userdebug image, GPT and super-partition metadata, the debug ramdisk's cpio in a legacy LZ4 frame)
- `display_link.rs` (the display link's `Stream`, `Listener` and `endpoint`: a Unix socket in `<avd>/simee/`, an owner-only named pipe on Windows)
- `golden.rs` (a settled "golden" userdata per system image (#226): the first AVD boots and settles once, later AVDs start from a clone of its disks)
- `gpu.rs` (`-gpu` modes and the AVD's `hw.gpu.mode`: which Vulkan ICD gfxstream runs on, with stock's fallbacks and their notices)
- `ini.rs` (`parse_ini`, the SDK's `key=value` files with comments skipped and later keys winning)
- `init_wait.rs` (the x86_64 images' first-stage `/init` without its 2 s wait for a `/dev/block/by-name/system` that never comes (#4826): the ramdisk archive with their own `/init`, two bytes changed; `EMU_INIT_WAIT=stock` or `simee.init.wait=stock` in `config.ini` boots it as shipped)
- `private.rs` (the modes of simee's own state beside an AVD (#1553): `<avd>/simee/` at 0700 and its screen-bearing files at 0600, an access list on Windows)
- `ramdisk_props.rs` (the archive with the ramdisk's `build.prop`, from which init takes the properties a boot sets: `slow_guest.rs`'s and `watch_adb.rs`'s in one)
- `relocate.rs` (moving an AVD to another AVD home, another volume included (#5613): copy, compare, rename into place, then remove the original; a kill at any step is finished by the next call)
- `relocate_tests.rs` (tests of `relocate.rs`: a move stopped at every step)
- `sdk_device.rs` (the SDK's device definitions for new AVDs of each form factor and the `config.ini` keys avdmanager writes for them)
- `slow_guest.rs` (`ro.hw_timeout_multiplier` for a guest whose CPU is emulated (#4490): its line in the ramdisk's `build.prop`, and the image's own lines for it, API 37.2's in `vendor` (#5297), made comments over the system disk's in-memory copy)
- `stock_scan.rs` (when a stock-emulator lookup reuses its last host-wide process scan: a TTL and the AVDs' lock files (#256))
- `suspend.rs` (a guest that may sleep, #5037: `-allow-suspend` and `simee.suspend=allow`, and the vsock driver such a boot gets: the ramdisk archive with the image's own module, one jump made a `nop`, since Linux up to 6.6 stops giving the device receive buffers after about two sleeps)
- `system_ca.rs` (the CAs declared for an AVD's image in `<avd>/simee/system-ca/` and the patch a boot lays over the system disk: the files in the system ext4 or EROFS (#2279), vbmeta's `HASHTREE_DISABLED`; what `network_inspect` checks first (#713))
- `testing.rs` (fixture system images (`testing` feature))
- `unmodified.rs` (`-unmodified-image` and `simee.image=unmodified`: a boot of the Android image as shipped, and what is refused beside it)
- `vendor_fix.rs` (the `sim_core::vendor_fix` fixes for an AVD's image as writes over the system disk's in-memory copy: the file found in super's ext4 `vendor`, rewritten in place at its extents (#1542); the guest driver's sleeping waits, which a KVM boot asks for (#5470))
- `volume.rs` (what the file system under a directory can do (#5614), tried with small files: clones, holes, locks, sockets, modes; `take_lock`, which refuses a lock that keeps nobody out)
- `volume_tests.rs` (tests of `volume.rs`, one of them on the file systems `scripts/check-volumes.sh` mounts)
- `watch_adb.rs` (the API 36 Wear images' USB properties as their boot ends with them, set from the start, so that Android has no reason to stop adbd (#5275))

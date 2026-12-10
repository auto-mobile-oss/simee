# crates/emu-avd: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

`Env` (SDK/AVD paths), `Avd` (config, `profile()`), `NewAvd` (`for_profile`), running-instance advertisements (`Running`)

- `adbkey.rs` (the host's adb key in adb's directory, `ANDROID_USER_HOME` else `~/.android`: loaded, or made in adb's format (2048-bit PKCS#8 PEM, mode 0600, and `adbkey.pub`, 0644), and adbd's token signed as adb signs it; sim-android re-exports it)
- `balloon_driver.rs` (`-balloon`'s driver loaded without root, #2719: `virtio_balloon.ko` and what it needs read from the image's `system_dlkm` (else `vendor_dlkm`, else vendor's `/lib/modules`), and the archive appended after the ramdisk with first-stage init's module lists extended)
- `debug_boot.rs` (`emu -debug-boot`: the matching userdebug image, GPT and super-partition metadata, the debug ramdisk's cpio in a legacy LZ4 frame).
- `display_link.rs` (the display link's `Stream`, `Listener` and `endpoint`: a Unix socket in `<avd>/simee/`, an owner-only named pipe on Windows)
- `stock_scan.rs` (when a stock-emulator lookup reuses its last host-wide process scan: a TTL and the AVDs' lock files; #256), `BootConfig`, ini parsing
- `system_ca.rs` (the CAs declared for an AVD's image in `<avd>/simee/system-ca/` and the patch a boot lays over the system disk: the files in the system ext4 or EROFS (#2279), vbmeta's `HASHTREE_DISABLED`; what `network_inspect` checks first; #713)
- `testing.rs` (fixture system images, `testing` feature)
- `vendor_fix.rs` (the `sim_core::vendor_fix` fixes for an AVD's image as writes over the system disk's in-memory copy: the file found in super's ext4 `vendor`, rewritten in place at its extents; #1542)

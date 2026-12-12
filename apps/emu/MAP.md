# apps/emu: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the Android emulator binary, a drop-in for the SDK's `emulator`: `args.rs` (SDK flags)

- `authorize.rs` (the first boot of an API 29/30 user image: a debug boot pushes the host's adb key to `/data/misc/adb/adb_keys`, then the guest reboots normally; #2295)
- `console.rs` (console server, running-instance file; its commands build and test on any host)
- `display_server.rs` (frames and input on `display.sock` (an owner-only named pipe on Windows), frames through a shared ring for clients that ask; builds and tests on any host)
- `grpc.rs` (stock's gRPC service, opt-in with `-grpc <port>` or `SIMEE_EMU_GRPC`, on 127.0.0.1 with the token in the running-instance file (0600): `streamAudio` from the sound card's tap, `injectAudio` into its capture, other methods UNIMPLEMENTED; its `Limits` bound what a peer can make it hold, docs/android.md "The gRPC service")
- `instance.rs` (disks, bootconfig, boot props)
- `provision.rs` (`-provision`, `-list-images`)
- `sdk_root.rs` (the SDK root `build.rs` bakes into rpaths, in the runtime's order: `ANDROID_HOME` when a directory, else `ANDROID_SDK_ROOT`; #2557)
- `software.rs` (software mode's boot on x86_64 Linux: QEMU's TCG with emu's devices). Boots on Apple silicon, and x86_64 images on x86_64 Linux in software mode; elsewhere it lists, creates and provisions AVDs.
- `stock_flags.rs` (the SDK emulator flags emu does not act on, classed harmless, unsupported or refused; docs/android.md "SDK emulator flags"; #3274)

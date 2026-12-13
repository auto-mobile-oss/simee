# apps/emu: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the Android emulator binary, a drop-in for the SDK's `emulator`: `args.rs` (SDK flags)

- `authorize.rs` (the first boot of an API 29/30 user image: a debug boot pushes the host's adb key to `/data/misc/adb/adb_keys`, then the guest reboots normally; #2295)
- `console.rs` (console server, running-instance file; its commands build and test on any host)
- `display_server.rs` (frames and input on `display.sock` (an owner-only named pipe on Windows), frames through a shared ring for clients that ask; builds and tests on any host)
- `grpc.rs` (stock's gRPC service, opt-in with `-grpc <port>` or `SIMEE_EMU_GRPC`, on 127.0.0.1 with the token in the running-instance file (0600): `streamAudio` from the sound card's tap, `injectAudio` into its capture, and the unary `getStatus`, `sendTouch`, `sendKey`, `getScreenshot` and `setVmState` through the `Input`, `Frames` and `Run` hooks, other methods UNIMPLEMENTED; its `Limits` bound what a peer can make it hold, docs/android.md "The gRPC service")
- `grpc_machine.rs` (the real `Input`, `Frames` and `Run` behind the gRPC unary methods: touch and key events to the virtio input devices, the display's upright frames, and the run state, where only RUNNING can be set)
- `instance.rs` (disks, bootconfig, boot props)
- `provision.rs` (`-provision`, `-list-images`)
- `quit_after_boot.rs` (`-quit-after-boot <timeout>`, #3594: exit 0 as soon as the guest reports boot completed, as stock 37.2.13 does; the timeout is checked as stock checks it and, as there, never ends a boot early; builds and tests on any host)
- `report_console.rs` (`-report-console <socket>`, #3594: the bound console port sent to a script's TCP or Unix socket, as a client with retries or as a one-connection server, before the guest starts; `emu_proto::report_console` parses the value; builds and tests on any host)
- `sdk_root.rs` (the SDK root `build.rs` bakes into rpaths, in the runtime's order: `ANDROID_HOME` when a directory, else `ANDROID_SDK_ROOT`; #2557)
- `software.rs` (software mode's boot on x86_64 Linux: QEMU's TCG with emu's devices). Boots on Apple silicon, and x86_64 images on x86_64 Linux in software mode; elsewhere it lists, creates and provisions AVDs.

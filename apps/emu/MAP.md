# apps/emu: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the Android emulator binary, a drop-in for the SDK's `emulator`: `args.rs` (SDK flags)

- `authorize.rs` (the first boot of an API 29/30 user image: a debug boot pushes the host's adb key to `/data/misc/adb/adb_keys`, then the guest reboots normally; #2295)
- `console.rs` (console server, running-instance file; its commands build and test on any host)
- `container.rs` (`-backend container`, #210: Android in a container on the host's kernel through `emu_container`, with emu's ports, running-instance file and a console that says what a container lacks; emu itself is the container's helper under a hidden argument)
- `container_screen.rs` (the screen and input of a device in a container, #210: frames from `crates/emu-container/native/SimeeScreen.java`, run through adb, in a file shared with the guest and read only when a client wants one; touches, keys and the wheel go to the same program)
- `display_server.rs` (frames and input on `display.sock` (an owner-only named pipe on Windows), frames through a shared ring for clients that ask; builds and tests on any host)
- `drive.rs` (a device whose drive is unplugged or unmounted stops and says so; a start without it is refused, #5615)
- `first_boot.rs` (a new device's disks get their names when its first boot is over, and guest flushes reach the drive from then on, #3273)
- `fold.rs` (a foldable's hinge as stock's `FoldableModel` drives it: console `fold`, `unfold` and `posture`, the posture from the angle, the folded screen at the fold posture)
- `golden.rs` (the golden user data behind `-create-avd` (#226): boots the first AVD to the launcher and stops it through the console so its user data can be kept and cloned)
- `grpc.rs` (stock's gRPC service, opt-in with `-grpc <port>` or `SIMEE_EMU_GRPC`, on 127.0.0.1 with the token in the running-instance file (0600): `streamAudio` from the sound card's tap, `injectAudio` into its capture, and the unary `getStatus`, `sendTouch`, `sendKey`, `getScreenshot` and `setVmState` through the `Input`, `Frames` and `Run` hooks, other methods UNIMPLEMENTED; its `Limits` bound what a peer can make it hold, docs/android.md "The gRPC service")
- `grpc_machine.rs` (the real `Input`, `Frames` and `Run` behind the gRPC unary methods: touch and key events to the virtio input devices, the display's upright frames, and the run state, where only RUNNING can be set)
- `host_windows.rs` (emu's process plumbing on Windows: console control events as the stop request, no open-file limit to raise)
- `instance.rs` (disks, bootconfig, boot props)
- `locale.rs` (`-change-locale`, `-change-language` and `-change-country`: runs `sim_core::guest_flags`' commands through adb once the guest has booted)
- `netsim.rs` (joining a netsimd (#1454, #435): the Bluetooth group, finding or starting its netsimd and connecting the `bluetooth` port)
- `on_signal.rs` (shutdown signals (#388): SIGINT, SIGTERM and SIGHUP blocked in every thread and `sigwait`ed by one, a second exits at once with 128 + the signal)
- `profile.rs` (which display a boot on x86_64 Linux gives the guest (#1655): the AVD's own or the `software-lite` 540x960 at 30 Hz)
- `pins.rs` (the project file's pinned settings, #6174, put on a boot's options where no flag and no environment variable decides)
- `provision.rs` (`-provision`, `-list-images`)
- `quit_after_boot.rs` (`-quit-after-boot <timeout>`, #3594: exit 0 as soon as the guest reports boot completed, as stock 37.2.13 does; the timeout is checked as stock checks it and, as there, never ends a boot early; builds and tests on any host)
- `recording_doc.rs` (test only: docs/recording-format.md's tables are what `crates/sim-recording/testdata/format-v1.json` says, and `cargo xtask docs` writes them, #6294)
- `renderer_check.rs` (whether simee's own gfxstream renderer loads and starts here, asked in child processes before a boot commits to it, and Google's in its place when it doesn't and nobody named one, #2102)
- `refresh_rate.rs` (drawing above 60 Hz: an AVD with `hw.lcd.vsync` over 60 has its guest's `min_refresh_rate` raised to it after a boot, through `locale.rs`' adb)
- `report_console.rs` (`-report-console <socket>`, #3594: the bound console port sent to a script's TCP or Unix socket, as a client with retries or as a one-connection server, before the guest starts; `emu_proto::report_console` parses the value; builds and tests on any host)
- `sdk_root.rs` (the SDK root `build.rs` bakes into rpaths, in the runtime's order: `ANDROID_HOME` when a directory, else `ANDROID_SDK_ROOT`; #2557)
- `software.rs` (the boot on x86_64 Linux, on simee's own x86 board in this process (`emu_vmm::x86::android`): on KVM or, without it, with `-accel off` or `EMU_X86_CPU=soft`, on simee's own x86-64 CPU; a host that can run neither, `EMU_X86_BOARD=qemu` and `EMU_QEMU` end the start before anything is made, with what to do about it). Boots on Apple silicon, and x86_64 images on x86_64 Linux; elsewhere it lists, creates and provisions AVDs.
- `stock_console.rs` (the stock console commands simee doesn't carry out (#4608): their help and the answers stock gives to missing or wrong arguments, checked against a transcript of the SDK emulator)
- `vkprobe.rs` (the one-time check, in a child process, that gfxstream can bring up Vulkan on MoltenVK or KosmicKrisp, its verdict cached per renderer build)

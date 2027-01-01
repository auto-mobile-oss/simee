# simee-hostapp

`host_app` for iOS (experimental, docs/design/host-app-ios.md): an app built for the simulator as one confined process on an Apple silicon Mac,
on the installed iOS runtime's own libraries, with no simulator booted. Safe Rust; the native half in `native/` is source that the user's Xcode builds.

- `compiler.c` (put into the runtime's shader compiler: it listens without launchd)
- `frames.m` (put into the app: its frames in memory shared with simee, drawn when something changed and somebody watches, copied by the GPU alone, #6477)
- `launch.c` (the Mac's side: serves Metal and surfaces over registered Mach ports with no launchd, starts the shader compiler and the app through itself, which confines and checks before it becomes them, confines itself before the app runs, ends the run when the process that started it is gone, and says how it ended)
- `lib.rs` (the errors, and `support`, the one platform gate: Apple silicon Macs)
- `names.h` (every private name used, looked up before anything is changed)
- `native.rs` (the native half built with simee's Xcode at first use, in a directory named for the source, simee, the Xcode and the runtime; what a missing Xcode, SDK, license or setup says; tests in `native_tests.rs` over a fake `xcrun`)
- `ports.c` (put into the app: Metal, the shader compiler, trustd and surfaces from the launcher's ports; what else it asks for is noted)
- `run.rs` (one run: the `.app` checked, its folder and the four sandbox profiles written, the launcher started through `emu-hostart`'s `supervise`, results and pictures read as files the app could have changed; tests in `run_tests.rs`, over a fake launcher and, on a Mac, over the real one with what the sandbox has to stop tried inside and outside it; `hostile_tests.rs` has what an app could try through the shader compiler and through the port it asks the launcher at, and that a run ends whatever the app does)
- `runtime.rs` (the installed runtimes from `simctl runtime list`, a runtime's root and its shared library cache, its own or the one CoreSimulator made on the Mac)
- `stand_ins.m` (put into the app: the answers of the display, scene and event services a booted device runs)
- `steps.m` (put into the app: does the steps, waits until the screen stands still, writes elements and pictures)
- `trustd.c` (put into the runtime's `trustd`: it listens anonymously and sends its port to the launcher)
- `unavailable.m` (put into the app: "not available here" for share sheets, pickers, web views, notifications, biometrics and the keyboard)

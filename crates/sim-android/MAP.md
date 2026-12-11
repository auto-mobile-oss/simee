# crates/sim-android: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the Android backend's client: AVDs as labeled devices, system images as runtimes, AVD creation shaped by form factor, starting `emu` and waiting for boot, the console client (`console.rs`) and the display socket client (`display.rs`)

- `adb.rs` (how simee runs an adb operation on a device, #2237: `AdbOps` (`shell`, `push`, `pull`, `install`) over simee's own client or the `adb` binary, picked by `SIMEE_ADB` (`auto`: native for simee's emu, the binary as fallback when nothing ran; `native`; `binary`))
- `adb/key.rs` (the host's adb key: `emu_avd::adbkey`'s `AdbKey`, re-exported where the native adb client signs adbd's tokens)
- `adb/native.rs` (the native adb transport: TCP to emu's adb port beside any adb server, the handshake, `shell,v2`, `exec:`, `sync:` push and pull, install as push and `pm install`, kept connections and deadlines; tests against a fake adbd in `native_tests.rs`)
- `clock.rs` (the time deadlines read; a test makes it jump past one when a condition holds, so a timing test asserts on order, not elapsed time). No FFI.
- `compat.rs` (the compat framework's shell commands on a chosen adb transport, simee's own client or the `adb` binary, so a call says which ran; #2589)
- `compose_inspector.rs` (the Compose inspector: `native/compose_inspector.c`, a freestanding JVMTI agent built on demand with a host clang and `ld.lld` and cached by source hash, attached to an app's processes for one window of recomposition and skip counts; docs/research/compose-inspector.md)
- `compose_trace.rs` (a window of a running Compose app's trace sections: the app's tracers started and stopped by broadcast, `perfetto` over `adb exec-out`)
- `ctrlproxy.rs` (a blocking client for CtrlProxy's WebSocket protocol, #2457: connect over an `adb forward`ed port, requests answered by `requestId`, push events kept, timeouts and `reconnect`; the messages are `sim_core::ctrlproxy`)
- `files/app.rs` (`app_export` and `app_import` over adb: tar through `exec-out`, upload through the checked `write_file`, the destination's uid and `restorecon`)
- `foreground.rs` (`foreground`'s stock path, #2447: one `adb shell` of `sim_core::foreground::ANDROID_COMMAND` (activities, window policy, power, displays), read by `sim_core::foreground::android`)
- `forward.rs` (`adb forward` and `reverse`)
- `guest_clock.rs` (the guest's `CLOCK_MONOTONIC` over a persistent `adb shell` behind `ShellRunner`: 8 bracketed reads into `sim_core::clock`'s pair, reads a `clock` control event outdates dropped; #1043)
- `install.rs` (`install` with options, #2441: the stock path (`adb install`/`install-multiple`/`pm install-existing` through the binary) and the native one (files pushed over simee's own adb client, one `pm install-create`/`write`/`commit` session); the commands are `sim_core::android_install`'s; tests against a fake adb and a fake device)
- `mem.rs` (one app's smaps, meminfo, unreachable scan, `am dumpheap` and `debuggerd -b` native stacks (`native_stacks`) over adb)
- `mem_wedge.rs` (the processes whose leak scan timed out on API 34 and older and so are wedged, #2972: one line each in `<avd>/simee/mem-wedged`, checked before `mem_leaks` and `mem_alloc_sites` and dropped once the app runs under a new pid; `deadlocked` reads a `debuggerd -b` dump for a thread blocked in `malloc_disable`; `Adb::recover` returns a `Recovery` after a timeout: running, relaunched (with `verified`), force-stopped, wedged or unreadable; the errors that name the wedge and the relaunch)
- `method_trace.rs` (`method_trace`: `am profile start --streaming`, a window, `stop`, the file read over `adb exec-out cat` (256 MiB cap) and removed from the device on every path; #723)
- `settings.rs` (`settings get|put|delete|list` over adb's shell, #2444: the stock path of `sim-api`'s `settings`, refusals read as errors; arguments and parsing in `sim_core::settings_provider`)
- `settings_agent.rs` (the native path of `sim-api`'s `settings`, #2603: simee's settings agent `native/SimeeSettings.java`, which calls the settings provider directly as shell and never takes UiAutomation; built like `ui.rs`'s server, started once per device and reused, stopped with `{"op":"quit"}`; one JSON line each way per connection to `localabstract:simee-settings`, over the native adb client's `exchange` or an `adb forward`; it also carries `intent` and `app_links`' native path, #2617, and `content`'s (a provider's IContentProvider calls), #2775, and `ime`'s (IInputMethodManager's lists and the input_method service's shell command), #2770, and `app_ops` and `notification_policy`'s (the appops, notification and package services' shell commands and dumps), #2472, through `Adb::agent_request`)
- `tasks.rs` (the stock reads and runs behind `tasks` and `window_mode`, #2483: `dumpsys activity activities`, and a shell command whose `Error:` output counts as failure; parsing and commands in `sim_core::tasks` and `sim_core::window_mode`)
- `ui.rs` (`observe` and `watch`, #2104, and node and global actions, #2115 (`act`, `global`, sent once): simee's UiAutomation server `native/SimeeUi.java`, built with `javac` and `d8` and cached by source hash, pushed and run as shell through `app_process`, reached over `adb forward` to `localabstract:simee-ui`; the client speaks `sim_core::a11y::wire`)
- `ui_tests.rs` (tests for `ui.rs`: framing, the server's start and stop, and the client against a fake server)
- `users.rs` (the stock reads behind `users` and `getprop` and the root probe of `exec {root: true}`, #2474: `pm list users`, `am get-current-user`, one `getprop`, `id -u` then `su 0 id -u`; parsing in `sim_core::android_users`, `sim_core::getprop`, `sim_core::root_access`)
- `vm_profile.rs` (the whole-system profiler's device side, #186: emu's console `profile start|status` and the raw stacks it writes, `/proc/kallsyms` as root through `su 0` with `kptr_restrict` lowered for the one read and put back)
- `wear.rs` (the Wear OS adb bridge, companion handshake and unbridge)
- `wear_debug.rs` (a Play Store phone set up for account-free Wear pairing in one `emu -debug-boot`, then a normal boot; #424)
- `wear_direct.rs` (the account-free pairing's steps: flag, server row, restart, verify, remove; #1230)

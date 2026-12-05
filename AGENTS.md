# simee

iOS simulator and Android emulator devices from one Rust core. The iOS backend drives the host's
simulator service directly (device lifecycle, apps, framebuffer, HID input) with no stock simulator
app; the Android backend is `emu`, simee's own Android emulator on Hypervisor.framework that boots
unmodified SDK system images and matches the stock emulator's board, ports and console. The goal
for both is to match the stock tools exactly and then exceed them.

## Working rules

- New dependencies go in root `[workspace.dependencies]` with `default-features = false` and only
  the features used; crates reference them with `{ workspace = true }`.
- `unsafe` lives only in `crates/sim-coresim` (the Objective-C / IOSurface / VideoToolbox boundary),
  `crates/emu-hvf` (Hypervisor.framework, guest RAM, shared file maps, and `host`: the host syscalls std and rustix don't wrap, such as thread QoS and `_exit`), `crates/emu-kvm` (Linux KVM), `crates/emu-whpx` (the Windows Hypervisor Platform), `crates/emu-gfxstream` (the renderer), `crates/sim-winpipe` (Windows named-pipe identity and access lists, Ctrl+Break to a child's process group, private directories' access lists, Job Objects),
  `apps/emu`'s `shutdown_signals` (signal masks) and `host_windows.rs` (the console control handler), `crates/sim-encode`'s `src/linux.rs` (one OpenH264
  `SetOption` call: a runtime bitrate change), `crates/sim-hostclock` (one `clock_gettime(CLOCK_UPTIME_RAW)` call on macOS), `crates/emu-sparse`'s `src/macos.rs` (one
  `fcntl(F_PUNCHHOLE)` call; Linux punches holes through rustix's safe `fallocate`), `desktop/src/surface.rs` (the zero-copy
  bridge) and `crates/sim-camera`'s `avf.rs` (AVFoundation capture) and `v4l2.rs` (Linux V4L2
  ioctls). Every `unsafe` block carries a `// SAFETY:` comment
  (`clippy::undocumented_unsafe_blocks` is denied or warned there). Everything else forbids it.
- Private service APIs are reached by selector/symbol lookup at runtime and checked with
  `respondsToSelector:` / `dlsym` first, so a missing API is an `Error::Unavailable`, never a crash.
  Objects returned by I/O ports are remote proxies: call them through `rt::send_*` helpers, not
  `msg_send!` (whose debug signature check rejects proxied methods).
- In-device programs (`Device::exec`/`spawn`) run in the device's launchd namespace; their path
  must be prefixed with the runtime root (`Device::runtime_root`), or the host's binary runs.
- The injected shaper runs inside every process of a boot-injected device (SpringBoard included):
  keep it allocation-free on hot paths, never block in `close`/`read`/`write` for non-socket fds,
  and guard nested libSystem calls with `g_depth`. Rebuilding it changes its cached path, and
  `network_shape {inject:"boot"}` reboots devices still running an older build.
- Android: the guest-visible layout follows the stock board (`crates/emu-vmm/src/layout.rs`,
  `docs/reference/stock-board.md`): images hard-code device addresses (fstab, boot_devices).
  Change it only with evidence from a running stock emulator.
- Android: measure before optimizing. `emu -verbose` prints per-vCPU exit counts; `sample <pid> 5`
  shows host time per thread. Record results that change a design decision in docs/android.md.
- Android: never modify the stock emulator's files in an AVD directory; simee state lives in
  `<avd>/simee/` (console.log, emu.log, display.sock, `frames-<pid>-<n>.shm` marks of the `/simee-<pid>-<n>` shared memory frame rings, or `frames-<pid>-<n>.ring` frame ring files where there is no shared memory).
- Android: one emulator process per device (Hypervisor.framework allows one VM per process). Start
  guests with a recorded PID and stop them with `kill -INT <pid>`, `adb -s emulator-<port> emu kill`
  or `simee shutdown <avd>`; don't kill by name (other emulators may be running).
- Front ends drive Android devices the way any tool can: the console port (stock text protocol)
  and `<avd>/simee/display.sock` (`sim_core::stream`). `sim-android` is that client; it never
  links the VMM.
- Pure logic (device selection, gestures, key maps, pixel conversion, frames and PNG encoding,
  geometry) goes in `crates/sim-core` with unit tests; FFI crates stay thin.
- macOS-only crates gate themselves with a crate-level `#![cfg(target_os = "macos")]` and
  target-specific dependencies, so the shared core, the API and the CLI build and test on Linux.
  Callers gate their use the same way (`sim-api`'s `ios.rs` vs `ios_unavailable.rs`).
- The CLI is a thin front over `sim-api`'s method table: a new device command is an API method
  first, then a CLI subcommand that calls it.
- The MCP server (`crates/sim-mcp`) is another thin front over the method table: a new API method
  is a tool with no code in `sim-mcp`. Give a new parameter name its type in `sim-api`'s
  `schema.rs` (a test names the ones missing), put a method that can run for many seconds in
  `tools::LONG_RUNNING` so it becomes a task, and keep `docs/mcp.md`'s tool table in step (a test
  fails otherwise). Stdout is the protocol in `simee mcp`: print nothing to it.
- Every device, API method and UI element says which platform it belongs to: devices carry
  `platform`, `form_factor` and `sub_platform`; `help` lists each method's platforms. Validate a
  (platform, form factor) pair with `Kind::new`, which explains unsupported combinations.
- The workspace builds for `x86_64-pc-windows-msvc` (Android devices only; docs/development.md
  "Windows"). Code that must compile there names `sim_core::hostfs` (positional file I/O, `stat`
  fields, modes, process groups) and `sim_core::net` (Unix sockets) instead of `std::os::unix`:
  std's own types on unix, documented stand-ins on Windows. What can't work there yet answers
  `ErrorKind::Unsupported` and says what is missing, and a test that needs a Unix socket,
  `/bin/sh` or a hypervisor is gated `#[cfg(unix)]`, never dropped. Check a change from any host
  with `cargo xwin clippy --workspace --no-default-features --all-targets --target x86_64-pc-windows-msvc -- -D warnings`.
- Doctests are disabled; don't rely on them for coverage.
- `desktop/` and `website/` are separate workspaces (Rune is a large git dependency). Bump the Rune
  `rev` and every `[patch.crates-io]` entry together in both, and commit both `Cargo.lock` files.

## Benchmarks and public docs

The README and `docs/comparison.md` are how people decide whether to adopt this project. They
argue with measured numbers against the stock tools, so keep the numbers current:

- `docs/benchmarks.md` is the one source of numbers. Every row has the value for this project,
  the value for the stock tool where one exists, the date, the machine, and the command that
  reproduces it. The README and `docs/comparison.md` quote rows from it and never carry a number
  it doesn't have.
- A change that moves a published number updates its row in the same PR. A performance PR with
  no row to update adds one, or says in its description why the win isn't user-visible.
- Publish only a result the quiet-host protocol calls publishable: every `scripts/bench/` script
  waits for a quiet host (`scripts/bench/quiet.sh`) and writes a host record beside its results;
  `python3 -I scripts/bench/summarize.py check <result.json>` says whether a run may enter a table
  (gate passed, 3 or more rounds, no measure over its noise budget). `--no-quiet-gate` is for
  smoke runs. See `docs/research/bench-protocol.md`.
- Compare like with like: the same AVD or device type, host and day, both tools cold or both
  warm, median of at least 3 runs. Say what was run (`scripts/android-bench.sh`, `hyperfine`, a
  `--ignored` bench). A number measured on a different machine (a Linux VM bench) is labeled so.
- Never publish an estimate, a number from memory, or a comparison that wasn't run. An
  unmeasured claim goes under "Not yet measured" in `docs/benchmarks.md` until it is.
- Re-run the stock comparison when the README's headline rows are more than about a month old,
  or when the stock tools ship a new release, and update the date.
- Lead with what a user feels (time to a usable device, memory per device, time per automation
  step, what can be inspected), then link to the mechanism (`docs/android.md` "Performance
  notes"). State limits plainly in "Not yet": a reader who hits an undisclosed gap leaves.
- Keep the README short: what it is, the comparison, a quick start, links. Reference material
  lives in `docs/`. Write specific claims in plain sentences; no slogans, no superlatives
  without a number beside them.

## Build & validate

```bash
cargo c                      # check --all-targets
cargo t                      # nextest run (or: cargo test)
cargo lint                   # clippy --all-targets -D warnings
cargo fmt --all
cargo xtask check            # scripts/check.sh's steps, on any host (the Windows way; --quick, --all)
cd desktop && cargo test     # Rune headless view tests
```

After any change: `cargo c && cargo lint && cargo t`. Before pushing: `scripts/check.sh` (CI's
checks, fastest first: the script and docs linters (`scripts/lint.sh`, docs/development.md
"Linters"), fmt, sim-core for the website's wasm target, clippy for this host and for the other
platform's target, the tests,
the desktop when it changed; a few seconds warm). `scripts/install-hooks.sh` makes it the
pre-push hook. Coverage: `cargo llvm-cov nextest --workspace --summary-only` (CI's Linux job
fails under its `--fail-under-lines` floor; raise the floor with coverage, never lower it). On a non-macOS host, also lint the macOS
code (no linking needed): `rustup target add aarch64-apple-darwin` once, then
`cargo clippy --target aarch64-apple-darwin --no-default-features --config 'target.aarch64-apple-darwin.rustflags=["--cfg","simee_no_apple_sdk"]' --all-targets -- -D warnings`
(`--no-default-features`: aws-lc's C, behind inspection and TLS, needs an Apple SDK a Linux host
lacks; `simee_no_apple_sdk` drops blake3's C and str0m's CryptoKit shim, which need one too, and
nothing shipped sets it). With clang installed, the desktop's macOS code lints from Linux the same
way. `scripts/check.sh` and `cargo xtask check` run both and say so (docs/development.md "Linting
macOS code from Linux", which also lists the desktop tests only a Mac runs). Build a menu or any
other per-platform model as data on every host and keep only the native call behind
`cfg(target_os = "macos")`, so its tests run everywhere.

Unit tests never need a device or the hypervisor. Against a real device (see
docs/development.md):

```bash
SIMEE_E2E_UDID=<udid> cargo nextest run -p simee --test e2e
scripts/parity.sh <udid>                 # simee vs simctl
scripts/automobile-harness.sh <udid>     # auto-mobile drives a simee device
# Android (Apple silicon; cargo signs emu with the hypervisor entitlement via scripts/sign-run.sh)
cargo run -p simee-emu -- -avd <name> -show-kernel -verbose
adb -s emulator-5554 shell getprop sys.boot_completed      # after VMM changes, boot an AVD and check
SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android
scripts/automobile-harness-android.sh emulator-5554
# Many devices, both platforms: one private AutoMobile daemon, one session per device
scripts/automobile-farm.sh <udid> emulator-5554 emulator-5556
```

## Map

- `crates/sim-core` —
  - `platform.rs` (Android vs iOS, Apple and Android sub-platforms),
  - `form_factor.rs` (phone…vision, the support matrix and its reasons, reference profiles with screen, density, shape, fold and inputs, inference from Apple device types and Android AVD configs),
  - `device_icons.rs` (each kind's outline icon, drawn by the website and the desktop's create-device window),
  - device/runtime models (labeled with platform and form factor) and selection,
  - privacy service names,
  - geometry,
  - gesture planning,
  - HID usages and buttons (per form factor: the Siri Remote, crown steps, watch gestures, orientations and the Purple orientation message),
  - `carplay.rs` (StarkConfig, runtime gate),
  - `goldfish.rs` (stock emulator key names, the `qwerty2` key set, sensor masks),
  - `image_features.rs` (the renderer features an image's `advancedFeatures.ini` asks for, as stock maps them),
  - `pointing.rs` (what a press on a drawn screen becomes per form factor: a touch, `vision pinch` on a Vision Pro, `xr hand` on Android XR; #1220),
  - `ca_image.rs` (a CA as an Android system image carries it: the store file's name and contents, API 34+'s init script, which files an image gets; #713),
  - `textedit.rs` (`type`'s `mode` (keys, paste, auto) and the `clear` and `select` key chords, #1120),
  - `paste.rs` (`type_text`: which characters are typed and which pasted, and the hex form of the exact clipboard),
  - `console.rs` (what console commands end or delete, whose names emu's console parser shares),
  - `inspector.rs` (what the desktop's device inspector offers a device: tools, Tools sections and panes by (platform, form factor), each hidden one with its reason; #1350),
  - `xr.rs` (Android XR commands and the `xr_service` messages),
  - `vhal.rs` (the vehicle HAL's `EmulatorMessage` codec, property names and values),
  - `network.rs` (the stock console's `network speed|delay` presets, parsing and `network status` report),
  - `framebuffer.rs` (which framebuffer port is an Apple device's main display),
  - `ios_memory.rs` (an iOS device's memory with shared regions counted once across devices, per device and host; #1101),
  - `device_groups.rs` (the desktop's tabs layout, #1352: every device in one tab, the user's groups then runtimes, the Booted filter, which tabs fit the strip and which go to More),
  - `screen_events.rs` (what SimulatorKit's screen callbacks recorded, #1242: frames, properties changed, the surface pair attached or `(nil, nil)` detached; drained by the consumer),
  - `frame_trace.rs` (the frame trace: a fixed ring of per-frame stage times in host mono ns, off by default (`SIMEE_FRAME_TRACE=<prefix>`), `mark` one load when off; JSONL files per process and `analyze`, the per-stage percentiles and deadline misses; `examples/frame_trace.rs`; docs/android.md "Performance notes"),
  - `guest_time.rs` (the guest clock's model, #187: guest time as a function of host time under freeze, step and rate, the offset each transition programs, never backwards; step sub-steps over vtimer deadlines; rates, durations, the `clock` status line),
  - `scene/timeline.rs` (scripted 3D runs, #254: the script format, its planner into timed `scene_set` calls and the built-in demos; `sim-api`'s `scene_play.rs` runs a plan),
  - `hinge.rs` (a foldable's drawn hinge: motion profiles, postures, the `fold` throttle and when to ask a device its angle; #154),
  - BGRA→RGBA conversion,
  - `Frame` and PNG encoding,
  - `mark/` (the simee mark: the cut, its light, colors and motion states, a seam-free rasterizer and every file in `assets/brand/`; `docs/design/brand.md`),
  - `xcode.rs` (which Xcode simee uses: the pure choice among `DEVELOPER_DIR`, simee's own pin (#866, `tooling_xcode`), the selection and installed apps, ties to the non-beta then the smaller path)
  - and `xcode_host.rs` (its filesystem probe, once per process, and the pin file `<state dir>/xcode-pin` read on every call, from `state_dir.rs`, and `xcrun()`/`apply` giving children `DEVELOPER_DIR`; the same order lives in `scripts/xcode-env.sh`, which the scripts source),
  - `clock.rs` (the recording clock, #1034: `Instant` and wall-time mappings, the Android guest's adb pair and HVF vtimer, staleness after a `clock` step/freeze/rate and the tightest fresh pair; the raw reading is injected, callers pass `sim_hostclock::mono_ns`),
  - `hostfs.rs` and `net.rs` (the unix-only std calls and Unix sockets, by one name on every host: std's on unix, stand-ins on Windows),
  - `ffmpeg.rs` (the host's own ffmpeg for recordings, never provisioned: `SIMEE_FFMPEG` then `PATH`, probed once for version and the VP9/Opus encoders, install hints per host, #1047),
  - `exe.rs` (finding programs by each host's rules: `.exe` and PATHEXT, `;` in `PATH` on Windows; the Windows rules are data, tested everywhere),
  - `pipe.rs` (Windows named-pipe names, the SID-based default name and the owner-only SDDL: text only, tested everywhere),
  - `entropy.rs` (OS random bytes: tokens, ids, the guest's rng; Windows has no `/dev/urandom`),
  - `relaunch.rs` (which of a running emulator's own flags a reboot simee makes carries over (never a `-qemu` tail), its advertised `cmdline` parsed, and the refusal when `emu -dry-run` rejects the relaunch line; #1265),
  - `wear_direct.rs` (account-free Wear OS pairing on a rooted `google_apis` phone, #1230: the GMS flag broadcast, the connection-table SQL, the WearableService dump parser, the preflight),
  - `wear.rs` (Wear OS pairing: the `get-pairing-status` and `[EMULATOR_PAIRING:*]` parsers, companion choice, Play services gates, preflight, pair state),
  - `recording/` (recordings on disk, #1035: `listing.rs`: a `recordings` answer as the Recordings pane lists it, #1065: order (running first, then newest), titles (a `label` before the device's name), lengths, sizes, ages, video state words, search and totals;
    - `attach.rs` (what `recording_attach` and the perf window decide: an attachment's kind and checked name, a perf record's range on the recording clock, filling a sample gap from the store, #1045);
    - `queue.rs` (the host's transcode queue as the directories, `transcode.lock`, the quota and backlog limits and their refusals, #1064)
    - and `feed.rs` (the bounded drop-oldest queue behind `record_feed`);
    - `har.rs` (a recording's flows as HAR 1.2, #1069: wall times through the clock snapshots, `range` clipping; redaction is the caller's);
    - the versioned manifest and `RecordingStore` over `recordings/<device>/<id>/`;
    - every rewrite of an existing manifest goes through `update` under `manifest.lock` (`create` and `recover` write under it too, `delete` and `prune` re-check under it);
    - `track.rs`: track files and their 16-byte seek index, `TrackWriter`/`TrackReader`, cursors, `TrackSink` with `DiskSink` and the ring's `RingSink`, #1036;
    - `events.rs`: the typed lines `Event`, `LogLine`, `Flow`, `Sample`;
    - `ring.rs`: the always-on ring's `Ring` (#1049: segments and track lines in memory, evicted by window and byte budget, never mid-GOP; `rebase_line` for a save);
    - `perfetto_export.rs`: a recording as a Perfetto trace, a hand-written protobuf writer (`recording_export {format: "perfetto"}`, #1068);
    - with `perf/`, the modules that do file I/O),
  - `grpc/` (what a gRPC server speaks: HTTP/2 frames, HPACK with Huffman, length-prefixed messages and status trailers, the stock emulator's audio messages),
  - `perf/` (the performance store, #664: Gorilla-style blocks in `codec.rs`, tiers, rollups and retention in `tier.rs`, segment files, the one writer's lock and torn-tail recovery in `store.rs`, record manifests and their index in `record.rs`; the one module here that does file I/O; `examples/perf_bench.rs`, docs/research/perf-store.md; `live.rs`, budget rules over an in-memory head for the desktop's live alerts, #670, no file I/O),
  - `fmp4_read.rs` (reads what `fmp4.rs` writes: an init's SPS/PPS, a segment's samples and times, a sample back as Annex B; #1050),
  - `avcc_stream.rs` (the browser stream's envelopes, #1175: length, tag, an `avcC` config before each IDR whose parameter sets changed, length-prefixed key and delta samples, the end; `Framer` waits for an IDR first and after a loss; `Reader` parses them back),
  - `fmp4.rs` (a fragmented-MP4 muxer for live H.264: `init` and per-segment `moof`/`mdat`, Annex B in, length-prefixed samples out, a new init when the SPS/PPS change, and `sps_size`: the picture size an SPS says; #1037),
  - `http_body.rs` (which HTTP bodies are text: content-type kinds, charset, UTF-16, Windows-1252, UTF-8 sniffing, the display cap),
  - `hitches.rs` (an iOS app's frames from Core Animation `Commit` and UIKit `UpdateSequence` signposts in `log stream --signpost --style ndjson`: commit intervals, janky, missed vsyncs, hitch time; the fields it can't give and why; #676; docs/research/ios-app-frames.md),
  - `agtrace.rs` (AttributeGraph trace files: SwiftUI view body evaluations per view, passes and time),
  - `xctrace.rs` (xctrace's record and export arguments, the pairs it can't serve, the capture `Template`s and each one's Instruments template or refusal (`frames` is refused on a simulator: Animation Hitches is unsupported; #668), exported tables and the SwiftUI instrument's),
  - `choreographer.rs` (Android frames from a Perfetto trace's `Choreographer#doFrame` slices, no `trace_processor_shell`: the emulator emits no FrameTimeline; counts over the refresh budget, percentiles, the worst; #668),
  - `compose_inspector.rs` (the Compose inspector agent's report: parsing, readable composable names, merging processes, retracing a minified app),
  - `r8.rs` (R8 `mapping.txt`: names both ways, retrace through residual line ranges and inlined frames),
  - `startup.rs` (app-start timing, #166: `am start -W`'s `LaunchState`/`TotalTime` parsed, the start kinds, median and p90, and `FirstContent`, an iOS app's first content in screen hashes over time with the OS launch animation reported apart; `sim-api`'s `startup_time`),
  - `wav.rs` (a captured WAV read back: its level and strongest tone),
  - `perfetto.rs` (a Perfetto trace's ftrace print events, track events and CPU profile samples, read from the protobuf with no schema and no `trace_processor_shell`),
  - `profile/` (the whole-system profiler's symbols and output, #186: kallsyms and `System.map`, ELF `.symtab`/`.dynsym`, an address as a kernel, library, `[jit]` or `[unknown]` frame, folded stacks and the kernel's share, a Perfetto trace of `PerfSample` packets; docs/research/vm-profiler.md),
  - `art_trace.rs` (ART's streaming method trace, `am profile start --streaming`: methods, threads, exact calls and wall time per method with self time, composables by their `Composer` parameter; a cut or foreign file is an error or `Cut`, never a panic; `testing::Writer` encodes one; #723, docs/research/compose-method-trace.md),
  - `compose_trace.rs` (Compose's own trace sections as recomposition passes, per-frame work and per-composable counts, and the capture's config; docs/research/compose-trace.md),
  - `adb_server.rs` (whether an adb in the process table runs from a `platform-tools` directory, #859),
  - `tooling_policy.rs` (the tooling approval policy: ask/auto/never per class, the lock file, drift and pins, and the decision that `auto` needs a lock naming the exact revision; #863),
  - `webm.rs` (the recording's WebM reader: EBML header, Info, Tracks, Cues, per-frame presentation times over `Read + Seek`, `check`'s first/last-frame and duration gate, `time_of`'s offset arithmetic, `video_blocks`: where each frame's bytes are, for the player's decoder; truncated or malformed input is an error or `truncated`, never a panic; #1046),
  - `ivf.rs` (the IVF container's file and frame headers: how the player's decoder frames each unit for ffmpeg; #1054),
  - `tooling_cleanup.rs` (a cleanup plan as data: candidates, their order, the token that binds a deletion to the reviewed plan, selection of candidates and devices; #864),
  - `tooling_apply.rs` (what stage, apply and rollback decide before touching a file: disk-space estimate, the policy's answer as a gate, whether a running device uses the target; #862),
  - `redact.rs` (secret redaction: the MCP audit log's rules, shared with a recording's export; event and log rows, a `RULES` version),
  - `logview.rs` (the desktop Logs pane's line reading: level, time gutter and body of logcat and unified-log lines, and the find and rule matcher; #1468),
  - `log_stream.rs` (iOS `logs {stream: true}`'s kept `log stream`, #139: the compact lines' own timestamps, windows cut at them with continuation lines kept with their first, the ring's budget counting each line's overhead, and the one `predicate` every reader asks for that the device filters by),
  - `logline.rs` (a recording's log lines: logcat `-v threadtime,monotonic|epoch,usec` and `log stream --style ndjson` parsed, multi-line messages joined, stamps mapped onto the recording clock with the 2 s skew rule, the tap's bounded staging queue; #1042),
  - `overlay.rs` (the desktop's dev overlays as geometry and color: grid steps, the screen model's keep-out, ruler readings and edge snapping, hex/RGB/HSL and WCAG labels).
  - `androidmem/` (an app's `smaps`, `dumpsys meminfo` and `--unreachable` reports)
  - and `hprof.rs` (a heap dump's class histogram),
  - `apple_tooling.rs` (`simctl runtime list`/`match list`/`list devices` and `xcodes` output: the Apple tooling inventory, SDK-to-runtime mismatches and check; fixtures in `testdata/`),
  - `timeline.rs` (a recording's shared cursor: seek, anchors for rows sharing a time, follow, play and step; `timeline/lanes.rs`, #1066: the timeline's render model, time to x, zoom, per-column lanes, hit testing, the ruler),
  - `playback.rs` (the player's transport keys and commands, the speed ladder, a recording's frame index from its segments (`tfdt - video.tfdt_base_ns`) or WebM (`pts + video.offset_ns`), and the decoded GOP cache's plan: copy, carry on, or decode from the keyframe; #1054).

  No FFI.
- `crates/sim-coresim` — the service boundary: `Context` (service + device set), `Device`
  (lifecycle, apps, settings, orientation, CarPlay), `Display` (framebuffer surface, capture; main
  or external), `Hid` (touch, buttons, keyboard, the Digital Crown, watch gestures, the Siri
  Remote's touch surface, CarPlay touches), `carplay.rs` (attaching the CarPlay display), `nstat.rs`
  (NetworkStatistics, what `nettop` reads: when each TCP flow was opened). `rt.rs`
  holds the Objective-C runtime helpers.
- `crates/sim-debug` — host-side introspection (no FFI): the device's process tree and sockets
  from libproc data the caller reads (`sim_coresim::procs`) and passes in, traffic (`nettop`),
  containers and files (confined to the device data dir), crash reports.
- `crates/sim-netshape` — no-root network shaping: `native/netshape.c` (the injected socket/DNS
  shaper, built on demand with Xcode's simulator clang and cached by source hash; its portable
  core is tested on the host by `native/netshape_test.c` through `tests/native.rs`),
  `native/scproxy.m` (sets the device proxy in its `configd_sim`), `proxy.rs` (shaping HTTP/SOCKS
  proxy), `plain.rs` (plain HTTP routed request by request: each to the origin it names, in origin
  form, the upstream changed only once every response before it reached the client; #1823), `Profile`/`Rule` (the live profile file format).
  Inspecting proxy: `mock.rs` and `mock_h1.rs`/`mock_h2.rs` (mock rules, #708), `breakpoint.rs` (breakpoints, #709: rules, edits, and the
  registry of what is held, every hold with a timeout; the relays hold through the same mockers).
- `crates/sim-audio` — driverless per-device audio: `native/simaudio.swift` (process-tap helper,
  built on demand), capture/mute sessions, route and volume via the device's `audiosettings.plist`.
- `crates/sim-rtc` — the WHIP publisher (no async runtime): `whip.rs` (RFC 9725 client),
  `http.rs`/`url.rs` (blocking HTTP/1.1 on `std::net`), `h264.rs` (Annex B, access units, SPS
  `profile-level-id`, SPS/PPS before IDRs), `rtp.rs` (RFC 6184, FU-A), `publisher.rs` (str0m in
  RTP mode, one thread per publisher, the encoder callback). Docs: `docs/streaming.md`.
- `crates/sim-encode` — the H.264 encoder (safe; its FFI is `sim-coresim`'s `videotoolbox.rs`
  behind the `videotoolbox` feature, and `linux.rs`'s one call): `annexb.rs` (length-prefixed to Annex B, SPS/PPS before
  every IDR), `pacing.rs` (fps cap, idle heartbeat, strictly increasing PTS), `stream.rs` (the
  loop: `Source`, `Encoder`, `Controls`), `vt.rs` (`VtEncoder`, `Decoder`; macOS), `source.rs`
  (`IosSource` wraps the framebuffer IOSurface, `AndroidSource` copies emu's ring frames into an
  IOSurface pool; macOS); `examples/encode_bench.rs` (scripts/bench/encode.sh),
  `examples/publish_device.rs` (a device to WHIP). Linux: `linux.rs` (`OpenH264Encoder`, OpenH264
  built from source, behind the off-by-default `openh264` feature so the Linux cross-clippy from
  macOS needs no C++ toolchain), `i420.rs` (BGRA/RGBA to BT.709 I420 and the `max_size` downscale,
  on reused buffers), `android_frames.rs` (the display-socket reader both platforms' `AndroidSource`
  use), `linux_source.rs`, `build.rs` (a cargo warning when the feature builds OpenH264 on x86 without
  `nasm`, 2.4x slower); `examples/linux_bench.rs` (scripts/bench/encode-linux.sh). CI's `linux` job
  lints and tests the crate with `--features openh264`; `scripts/check.sh` doesn't.
- `crates/sim-whep-tests` — not published; Chromium WHEP playback tests (#268): `display.rs` (a synthetic
  device: an emulator's display socket serving a screen the test controls), `publish.rs` (that display through
  `AndroidSource`, the host's encoder and the WHIP publisher, stages timed, a stall switch), `chrome.rs` and
  `cdp.rs` (headless Chromium on a temporary profile, a blocking DevTools client), `viewer.rs` with `player.js`
  (a WHEP player page and its snapshots), `mcp_view.rs` (the MCP App view's own stream in Chromium, no media server: `simee-mcp`'s `/stream.avcc` decoded by `app.html` under a fake Apps host, #1175), `timeline.rs` (stage percentiles, freeze detection, color
  comparison), and the MediaMTX harness of `simee-rtc`'s tests by path. Linux needs `--features openh264`;
  tests print SKIP without Chromium or MediaMTX unless `SIMEE_REQUIRE_CHROME` / `SIMEE_REQUIRE_MEDIAMTX` is set.
  Docs: `docs/streaming.md` "Chromium playback tests".
- `crates/sim-bundle` — portable device bundles: manifest, LZ4 chunks, directory or tar (`lib.rs`, `manifest.rs`), the iOS data directory (`ios.rs`), and one app's bundle (#174): `app.rs` (what `include` takes, the manifest's `app`, the platform and API checks), `apptar.rs` (the filter every Android app tar passes both ways: no escaping paths or links, owner and mode kept) and `app_ios.rs` (an iOS app's containers found by their metadata, replaced on import; the host's plist reads, installs and launches behind `Host`).
- `crates/sim-android` — the Android backend's client: AVDs as labeled devices, system images as
  runtimes, AVD creation shaped by form factor, starting `emu` and waiting for boot, the console
  client (`console.rs`) and the display socket client (`display.rs`), `forward.rs` (`adb forward`
  and `reverse`), `wear.rs` (the Wear OS adb bridge, companion handshake and unbridge), `wear_direct.rs` (the account-free pairing's steps: flag, server row, restart, verify, remove; #1230), `files/app.rs` (`app_export` and `app_import` over adb: tar through `exec-out`, upload through the checked `write_file`, the destination's uid and `restorecon`), `mem.rs` (one app's smaps,
  meminfo, unreachable scan and `am dumpheap` over adb),
  `wear_debug.rs` (a Play Store phone set up for account-free Wear pairing in one `emu -debug-boot`,
  then a normal boot; #424), `compose_inspector.rs` (the Compose inspector: `native/compose_inspector.c`, a freestanding JVMTI agent
  built on demand with a host clang and `ld.lld` and cached by source hash, attached to an app's
  processes for one window of recomposition and skip counts; docs/research/compose-inspector.md),
  `method_trace.rs` (`method_trace`: `am profile start --streaming`, a window, `stop`, the file read over `adb exec-out cat` (256 MiB cap) and removed from the device on every path; #723),
  `compose_trace.rs` (a window of a running Compose app's trace sections: the app's tracers
  started and stopped by broadcast, `perfetto` over `adb exec-out`), `guest_clock.rs` (the guest's `CLOCK_MONOTONIC` over a persistent `adb shell` behind `ShellRunner`: 8 bracketed reads into `sim_core::clock`'s pair, reads a `clock` control event outdates dropped; #1043), `clock.rs` (the time deadlines read; a test makes it jump past one when a condition holds, so a timing test asserts on order, not elapsed time). No FFI.
- `crates/emu-hvf` — `Vm` (GIC, RAM mapping, SPIs), `Vcpu` (run/regs/vtimer), `GuestRam`,
  `SharedMap` (a file or shared memory object mapped shared: the display server's frame ring), `SharedView` (a client's read-only mapping of one) and `shm` (`shm_open` through rustix). `GuestRam`, `SharedMap` and
  `host` (thread QoS, process liveness) build on any unix host; the hypervisor (`hv.rs`) is Apple silicon only.
- `crates/emu-kvm` — Linux KVM on `kvm-ioctls`: `open` (checks `/dev/kvm` and says how to get
  access), `Vm` (memory slots, `KVM_IRQ_LINE`, ioeventfd, irqfd, the arm64 vGICv3), `Vcpu` and its
  decoded exits, `Kicks` (signals that force vCPU threads out of `KVM_RUN`). Linux only;
  `x86_tests.rs` drives real-mode guests on a host with `/dev/kvm` (CI's Linux job).
- `crates/emu-whpx` — Windows only (`#![cfg(windows)]`), the x86_64 Windows backend's `unsafe` (#247): `Api` (`winhvplatform.dll` looked up at runtime, so a host without the optional feature gets `Error::Unavailable`, never a loader failure), `available`, `Partition` (processor count, local APIC mode, setup, GPA mappings), `Vcpu` (run, cancel) and its `Exit`s. Skeleton: registers and interrupt injection come with the first boot. Design: `docs/design/x86-machine-model.md`.
- `crates/emu-vmm` — `x86/` (the backend-neutral x86_64 machine model, tested on every host: `layout.rs` the board's addresses, `acpi.rs` RSDP/XSDT/FADT/FACS/DSDT/MADT/HPET for a CPU count, `boot.rs` the 64-bit Linux boot protocol: bzImage header, e820, zero page, GDT, identity page tables and `LongModeState`; the seam WHPX and Intel Macs' VMX share), `machine.rs` (`run`), `layout.rs`, `board.rs` (DT), `hv/` (the hypervisor
  seam: one backend per host, each owning its vCPU run loop; `hvf.rs` has HVF's PSCI, WFI and
  wakers), `vcpu.rs` (what every backend shares: stop protocol, exit counters, MMIO dispatch,
  syndrome decoding), `profile/` (the whole-system profiler's guest-memory half, #186: the stage-1 page-table walk, the frame-pointer unwind, the sampler's schedule, overhead and budget behind the `VcpuRegs` trait a backend implements), `wake.rs`, `bus.rs`, `devices/` (PL011, PL031, goldfish), `virtio/` (mmio
  transport, queue, blk, rng, vsock, gpu with `legacy_asg.rs` (API 31–33's address-space graphics
  on the renderer's protocol), input incl. XR's dual-mode mouse, console, snd), `pipe/` (adb bridge, qemud
  services incl. `car.rs`, the vehicle HAL, and `xr.rs`, Android XR's `xr_service`), `modem/`,
  `disk.rs`, `boot.rs`, `display.rs` (`FrameStore`), `clock.rs` (the guest clock's runtime, #187: the `Gate` vCPUs pass before each entry, holds and offsets, a step's sub-steps, the rate driver, `ClockBackend` for each hypervisor; the PL031 reads its lead), `vhost_user.rs` (serves a device to QEMU
  over vhost-user, for software mode on Linux; `examples/vhost_user_vsock.rs`), `vfio_user.rs`
  (serves a PCI function over vfio-user: the goldfish address space, and the goldfish pipe's
  carrier), `acpi.rs` (the SSDT that describes the pipe to x86 guests), `soft.rs` (software mode:
  QEMU's command line for stock's x86 board, the device set it serves, QEMU's supervision);
  `examples/soft_devices.rs`
  serves the whole software-mode device set. Everything but `machine.rs`, `hv/` and
  `virtio/gpu.rs` builds and tests on Linux: put device logic there, not behind the hypervisor.
- `crates/emu-container` — the container backend's host side, safe Rust (Android's userspace in a
  container on the host's kernel, #210): `probe.rs` (binderfs, memfd, cgroups v2, user namespaces,
  overlayfs, each missing piece with its fix, over an injectable `/proc` and `/sys` view),
  `select.rs` (KVM, then container, then TCG; `-backend` overrides; `choose` is the one call
  `apps/emu` makes), `image.rs` (the official Redroid image pinned by SHA-256; a download only on
  request), `launch.rs` (the namespaces, id maps, mounts and `/init` arguments as data, run
  through `unshare(1)`; container root is a subordinate id, never the user's uid or root's),
  `net.rs` (the container's own network namespace: pasta, slirp4netns or a veth pair, adb only on
  `127.0.0.1`), `helper.rs` (`pivot_root`, `become-root` and parent-death, via rustix's safe
  wrappers). Tests use fake trees; `SIMEE_E2E_CONTAINER=1` runs the launcher against the host's kernel.
- `crates/emu-avd` — `Env` (SDK/AVD paths), `Avd` (config, `profile()`), `NewAvd`
  (`for_profile`), running-instance advertisements (`Running`), `stock_scan.rs` (when a stock-emulator
  lookup reuses its last host-wide process scan: a TTL and the AVDs' lock files; #256), `BootConfig`, ini parsing,
  `system_ca.rs` (the CAs declared for an AVD's image in `<avd>/simee/system-ca/` and the patch a boot lays over the system disk: the files in the system ext4, vbmeta's `HASHTREE_DISABLED`; #713), `testing.rs` (fixture system images, `testing` feature), `debug_boot.rs` (`emu -debug-boot`: the matching userdebug image, GPT and super-partition
  metadata, the debug ramdisk's cpio in a legacy LZ4 frame).
- `crates/emu-sdk` — Java-free provisioning: repository manifests, verified downloads, the
  on-demand gfxstream renderer; `local.rs` (an installed package's revision and who installed
  it); `tracing.rs` (`libtracing_perfetto.so` from Google's Maven on `emu -provision-tracing`: pinned size and SHA-256 per version, #730); `stage.rs` (stage, then apply: `staged/` with `staged.json`,
  one rollback copy per package in `simee/previous/` kept until the next apply or 7 days,
  `rollback`, `prune` (also of interrupted runs' leftovers), `history.jsonl`, a per-package
  `File::lock` held across stage and apply). No hypervisor crate: `sim-api` can link it.
- `crates/sim-hostclock` — `mono_ns()`, the host's raw monotonic clock as an integer (`CLOCK_UPTIME_RAW` on macOS,
  `CLOCK_MONOTONIC` elsewhere, comparable across processes). Its own crate so `sim-core` stays FFI-free and
  nothing links the hypervisor for it.
- `crates/emu-sparse` — hole punching (`punch_hole`, `is_unsupported`) and `zero_runs`/`compact` (finding and punching an image's zero runs, for `tooling_cleanup`) for `emu-sdk`'s sparse
  unpack and `emu-vmm`'s disks: rustix's `fallocate` on Linux, `fcntl(F_PUNCHHOLE)` on macOS.
- `crates/emu-gfxstream` — `stream_renderer_*` FFI (macOS `.dylib`, Linux `.so`; `macho.rs` and
  `elf.rs` list what to preload); `examples/renderer_caps.rs` checks a renderer.
- `crates/emu-ext4` — the native ext4 formatter for first-boot userdata, `read.rs` (one file
  out of an ext4 image: extents, hashed directories, bounds-checked) and `edit.rs` (a file or
  directory added to an existing ext4 as block writes laid over it, checksums and hashed
  directories kept, the image only read; #713). `crates/emu-fdt` — the
  device tree writer.
- `crates/sim-winpipe` — Windows only, the `unsafe` behind the pipe transport: `current_user_sid`, `server_user_sid` and `owner_sid` (the account behind a token, behind a pipe's server, and owning a pipe), `connect` (a pipe's client end at `SECURITY_IDENTIFICATION`), `dacl` (a pipe's access list from its handle) and `path_dacl` (a file's or directory's, by path), `create_dir_with_sddl` (a directory made with its own access list: unix's 0700 as `sim_core::hostfs::PRIVATE_DIR_SDDL`, used by `emu_avd::private::private_dir` and `sim-api`'s `private_state_dir`), `ctrl_break` (Ctrl+Break to a child started with `CREATE_NEW_PROCESS_GROUP`, how `sim-android` asks it to stop), `Job` (a child and what it starts in a Job Object, killed whole: `sim-api`'s `procgroup`, the Windows side of a unix process group). `sim-api`'s `transport.rs` uses it.
- `crates/sim-api` — the JSON-lines unix socket API:
  - `METHODS` table and dispatcher (`methods.rs`),
  - parameter parsing (`params.rs`),
  - the performance store's `perf_*` (`perf.rs`),
  - `tooling_policy` and `tooling_pin` (`tooling/policy.rs`: `<state dir>/tooling.json`, the lock file),
  - `tooling_stage`,
  - `tooling_apply` and `tooling_rollback` (`tooling/change.rs`: stage and switch packages through the policy and the in-use check, `when: idle` waiting inside the call; the files are `emu-sdk`'s `stage.rs`),
  - `tooling_cleanup` (`tooling/cleanup.rs`: the dry-run plan and its `plan_token`, then only that plan's candidates, each re-checked before it goes; compaction punches holes through `emu-sparse`; the plan's data and token are `sim_core::tooling_cleanup`; iOS is #864's follow-up),
  - `tooling_check` (`tooling/check.rs`: installed against the SDK manifests per install channel, `last-check.json` and the daily background check; the comparison is `emu-sdk`'s `update.rs`, and its install marker `local.rs`' `.simee-install.json`),
  - `tooling_inventory` (`tooling.rs`: the SDK's packages, simee's renderer, every known AVD home's AVDs, orphans and goldens; `tooling/registry.rs`: the AVD homes and device sets simee has used, #834),
  - `app_export` and `app_import` (`app_bundle.rs`: both platforms' API halves; iOS's host side in `ios.rs`),
  - the iOS backend's methods (`ios.rs`; on non-macOS hosts `ios_unavailable.rs`; `ios_logs.rs`: `logs {stream: true}`'s kept streams, a lock per device, stopped by a signal outside every lock and at shutdown, #139),
  - `record/` (`record_*`, `recordings`, `recording`, `recording_events`, `recording_frame` and `recording_delete`, #1040, #1050: `mod.rs` the process's take registry, leases and the methods, and the routing of the owner's methods;
    - `owner.rs` the device's recorder owner, #1064 (`owner.lock`, `owner.json`, `owner.sock`, who owns a device, the owner cache);
    - `feed.rs` `record_feed`'s sending queue;
    - `events.rs` the events track's source (the dispatcher hook: input, device and app calls on a recorded device become `events.jsonl` rows, `note_input` for direct input, #1041);
    - `worker.rs` who starts the transcode worker (startup scan, the detached child);
    - `read.rs` `recording_events` (pages of a track, `q`, redaction, `reveal`);
    - `export.rs` `recording_export` (a registry of formats; `har` first, #1069);
    - `attach.rs` `recording_attach` and the automatic attach of a perf record committed during a recording (#1045);
    - `perf_window.rs` `perf/samples.jsonl`: the 1 Hz frame samples of a take, and the perf store's gaps filled at stop;
    - `frame.rs` `recording_frame` (the segments' GOP decode or the WebM through ffmpeg, the 8-frame cache);
    - `decoder.rs` `RecordingDecoder`, the desktop player's persistent decoder (#1054: one frame at a time into a `Codec` kept open, the host's ffmpeg reading IVF or OpenH264; tests in `decoder_tests.rs`, ffmpeg's SKIP unless `SIMEE_REQUIRE_FFMPEG`);
    - `take.rs` one take's worker on a subscription to the device's shared encoder (`sim_encode::hub`);
    - `segments.rs` the 2 s fMP4 segments (`Cutter` in memory, shared with the ring), `init.mp4` and `index.jsonl`;
    - `ring.rs` `record_ring` and `record_save` (#1049: the ring's worker in the owner, saves rebased through `tfdt_base_ns`, admission's reservation);
    - `status.rs`;
    - tests on fake media everywhere unix and, with `--features openh264`, on the real encoder and `simee-whep-tests`' synthetic display),
  - the Android backend's methods (`android.rs`; the memory tools and their perf-store records in `android_mem.rs`; `android_ui_updates.rs`: `ui_updates` from the Compose inspector, or with `source: "trace"` from a Compose app's own trace sections),
  - the `tooling_*` methods (`tooling.rs`, `tooling/`; Apple's half in `apple.rs`),
  - server and client (`lib.rs`),
  - `video.rs` (a device's live H.264 for a viewer in this process, #1175: a short-queued subscription to the device's shared encoder, an IDR first),
  - `ui_trace.rs` (`ui_updates` on iOS: the files it shares with `native/uitrace.c`, the library `launch {ui_trace}` inserts so SwiftUI traces its own updates),
  - `xctrace.rs` (running xctrace with a deadline),
  - `transport.rs` (the `Stream` and `Listener` the server and client use: a Unix socket, or a named pipe only its owner can open on Windows, whose server a client checks; docs/api.md "Transport").

  The CLI, the socket and the desktop panel all go through it; add a capability here once and every surface gets it.
- `crates/sim-mcp` — the MCP server behind `simee mcp` (stdio, and Streamable HTTP in `http.rs`; no
  FFI; its one optional dependency set is the `tls` feature, on by default in `simee` (#714): rustls on the
  aws-lc-rs provider, rcgen, aws-lc-rs; `http/conn.rs` is what a connection reads and writes through, plain or
  TLS, with reads bounded by one deadline, and `http/tls.rs` the certificates and handshake):
  `rpc.rs` (messages, versions, error codes), `server.rs` (which request does what; the current
  revision statelessly, `initialize` for older clients), `tools.rs` (one tool per `METHODS` entry,
  annotations, results, which methods are tasks), `resources.rs` (`simee://` URIs), `tasks.rs` (the
  Tasks extension), `watch.rs` (polled change notifications), `app.rs` + `app.html` (the device
  view, an MCP App: a WebCodecs player for the HTTP stream, screenshots otherwise), `viewer.rs` (its `/stream.avcc` over HTTP, #1175: tickets that name a device and carry the client's guarded backend, the pump, backpressure), `backend.rs` (`Backend`: `sim-api` in production, a fake in tests; worker
  threads). Agent safety (docs/mcp-safety.md): `safety.rs` (confirmations,
  the policy's guarded backend, which devices a call names), `policy.rs`, `audit.rs`, `drain.rs` (stop
  taking calls on SIGINT/SIGTERM and wait for those in flight). Parameter schemas come from `sim-api`'s `schema.rs`. `tests/conformance.rs` pins the protocol revisions and checks negotiation on both transports (the `MCP conformance` workflow; docs/mcp.md "Conformance"). Docs: `docs/mcp.md`, `docs/mcp-clients.md` (`simee mcp install`).
- `apps/simee` — CLI: argument parsing and output formatting over `sim-api`'s methods (`record_cli.rs`: `record`, `recordings` and `recording`, the foreground `record start` being the owner of its take);
  `tests/e2e.rs` runs against a booted iOS device when `SIMEE_E2E_UDID` is set,
  `tests/e2e_android.rs` against a running AVD when `SIMEE_E2E_AVD` is; `tests/mcp.rs` runs
  `simee mcp` as a subprocess against a fake emulator.
- `apps/emu` — the Android emulator binary, a drop-in for the SDK's `emulator`: `args.rs` (SDK
  flags), `instance.rs` (disks, bootconfig, boot props), `console.rs` (console server,
  running-instance file; its commands build and test on any host), `display_server.rs` (frames
  and input on `display.sock`, frames through a shared ring for clients that ask; builds and
  tests on any host),
  `grpc.rs` (stock's gRPC service, opt-in with `-grpc <port>` or `SIMEE_EMU_GRPC`, on 127.0.0.1
  with the token in the running-instance file (0600): `streamAudio` from the sound card's tap,
  `injectAudio` into its capture, other methods UNIMPLEMENTED; its `Limits` bound what a peer
  can make it hold, docs/android.md "The gRPC service"), `provision.rs` (`-provision`, `-list-images`), `software.rs` (software mode's boot on x86_64
  Linux: QEMU's TCG with emu's devices). Boots on Apple silicon, and x86_64 images on x86_64
  Linux in software mode; elsewhere it lists, creates and provisions AVDs.
- `desktop/` — Rune app, one window for both platforms:
  - `device.rs` (the live iOS device facade; a stub where there's no simulator service, so the window builds and tests on Linux),
  - `ios.rs` (live iOS device, capture thread; macOS),
  - `surface.rs` (zero-copy IOSurface bridge; macOS),
  - `android.rs` (live Android device: frames and input over `display.sock`),
  - `mark.rs` (the mark drawn live: the activity indicator and each device's state),
  - `controls.rs` (the toolbar each platform and form factor gets),
  - `debug.rs` (debug panel: tabs, API worker thread, views),
  - `split.rs` / `split_view.rs` / `windows.rs` (split panes in every window, panes moving between windows),
  - `registry.rs` (the panel's panes, the Tools pane's sections and tools as data, and the saved layout: add a pane, section or tool there),
  - `tools.rs` (the Tools pane: iOS's controls and the method table as `Tool`s, in sections you collapse, move, hide and pin from),
  - `palette.rs` (⌘⇧P: tools, panes, sections and devices by name; destructive tools ask first),
  - `overlays.rs` (dev overlays over the screen, #190: grid, safe area, ruler, magnifier and color picker; their tools and readout),
  - `layouts.rs` (prototype window layouts for many devices behind `SIMEE_LAYOUT=rail|grid|tabs|placed`, #281; `docs/design/desktop-layouts.md`),
  - `tabs.rs` (the tabs layout, #1352: a tab per group of devices, the user's groups and drag into them, the Booted filter, the More overflow; the logic is `sim-core`'s `device_groups.rs`; scenes `tabs-*`),
  - `placement.rs` (what each pane is about, #1348: device or host; host panes are pages of the left pane's bottom group, shown in the stage's place: Tooling, Recordings and Camera sources in every layout with a left pane (#1349, #1372), folded under a disclosure past five entries; scenes `placed-*`),
  - `player.rs` (playback mode, #1054: a `PlaybackSession` per open recording with its cursor, the transport's keys and buttons, a persistent decoder thread over a `Source` (the API's `recording_frame` in the window, a fake in tests) keeping the decoded GOP, the stage showing the recorded frame with the live controls dimmed and labeled; scenes `playback`, `playback-foldable`, `playback-watch` and their -light),
  - `timeline.rs` (the playing recording's timeline under the transport, #1066: the lanes over `sim_core::timeline::lanes`, hover, click to seek, drag to select, wheel zoom, hidden lanes in `registry.rs`' prefs, `perf_record_open` on an attachment; the `PlaybackSession` holds it beside its cursor, which it reaches through `Hooks`; scenes `timeline`, `timeline-light`),
  - `events.rs` (the playing recording's rows, #1056: the Events pane (`PaneId::Events`) and the Logs and Network panes in playback, read through `recording_events` with the search as `q`, the session's cursor lighting a row in each, click and ↑/↓ to seek, Follow and its chip, a flow's detail; scenes `playback-events`, `playback-logs`, `playback-network`),
  - `recordings.rs` (the sidebar's Recordings pane, #1065: every recording on the host, open (emits `Action::OpenRecording`; the player handles it), keep, rename, export (`recording_export`: format, redacted unless a confirmed reveal) and attach a file (`recording_attach`, also by dropping one on a row) and delete (asks first), over the debug panel's API worker with no device named; the palette lists recordings by name; its list logic is `sim_core::recording::listing`; scenes `pane-recordings`, `pane-recordings-empty`, `recordings-delete`, `recordings-rename`, `recordings-export`, `recordings-attach`),
  - `share.rs` (the Share control, #266: the toolbar's Share starts `stream_start` of the stage device, a plate shows its state, the WHEP URL with Copy, and Stop; the lease renewed by `stream_status`; the states are `share::Machine`, tested against a fake API; iOS and Android, every form factor, main window only; scenes `share-*`),
  - `logs.rs` (the Logs pane, #1468: monospaced virtualized rows, wrap, a sticky time and level gutter, level colors, a find box and saved highlight rules, kept per window; scenes `logs-*`; the parsing and matching are `sim-core`'s `logview.rs`),
  - `mocks.rs` (the Network pane's mock editor, #708: the device's rules, a form over `network_mock`, rules kept as JSON so an edit changes only the form's fields),
  - `breakpoints.rs` (the Network pane's paused requests, #709: what `network_paused` lists, Continue, Drop and a form whose edits become `network_release`'s `edit`; scene `network-paused`),
  - `perf_pane.rs` (the sidebar's Performance pane, #670, #664: charts of the metrics the settings' `perf_budget` (or a default budget) names over a 1 m / 15 m / 1 h / 24 h range (raw 1 s points to 15 m, the 10 s and 1 min tiers past it), `sim_core::perf::live`'s breach spans shaded on them (scanned over raw samples, the last 15 min of a longer range), every record `perf_series` returns as a marker at its span in a lane under the charts that opens it (`perf_record_open`, through `timeline::open_record`), and a pass/fail line from `perf_check` asked with `fail_on: "never"` so an open pane records nothing; its own worker, at most once a second while on screen; scenes `perf-breach`, `perf-pass`, `perf-records`, `pane-performance`),
  - `database.rs` (the Database pane, #1852, both platforms: apps, `db_list`'s databases, `db_tables`' tables, a table's rows paged through `db_query`, a read-only query box with its error inline, writes (the box's Write… and cell edits as one bound `UPDATE`) through `db_exec` behind the confirmation sheet; live checks at most once a second with `if_changed`, redrawing only on a change; every call on the debug panel's slow lane; scenes `pane-database`, `pane-database-query`, `-query-error`, `-edit`, `-confirm`),
  - `prefs_pane.rs` (the Preferences pane, #180, both platforms: apps, then `prefs_stores`' stores, then keys with types and values from `prefs_read`; `prefs_watch` live, the last changes highlighted; type-aware editing in place, arrays and dictionaries as trees whose leaf edits write the whole key; add a key, delete one through the confirmation sheet; what a write did to the app (Android's stopped app, with Launch); over the debug panel's worker; scenes `pane-preferences`, `preferences-edit`, `preferences-add`, `preferences-delete`, `preferences-relaunch`),
  - `tooling_pane.rs` (the Tooling pane, #868, a page of the left pane's bottom group, never an inspector tab (#1349), one section a platform: the Android SDK's inventory, updates with stage/apply progress and Cancel, and the cleanup plan with a check box per candidate; Xcodes, simulator runtimes, SDK mismatches and the simulator cleanup plan, #1371; its own worker, the `tooling_*` methods, every change through the confirmation sheet; scenes `pane-tooling`, `tooling-running`, `tooling-confirm`, `tooling-apple`, `tooling-apple-confirm`),
  - `settings_window.rs` (the Settings window, ⌘,, #1370: what is set once for the host and every device, pages over a `Host` trait so they run in their own native window or, headless, over the main window; edits are `Change`s the main window's settings store applies, the hard-to-undo ones (resetting pane widths or Tools sections, showing hidden devices, `delete: auto`) through the confirmation sheet; the tooling policy and pins through `tooling_policy`/`tooling_pin`; the Network page, the host's inspection CA and the devices given it through `inspect_ca`, which the Certificates pane opens with `open_on`, #1372; scenes `settings-*`),
  - `camera_tool.rs` (the sidebar's Camera pane: the device's links, a list to link from, drags and file drops; and the Camera sources host page, #1372: the camera permission, the catalog's previews over `simee-camera`'s hub, which devices use each source; scenes `placed-camera-sources`, `camera-sources-blocked`),
  - `icons.rs` (SVG icons),
  - `keys.rs` (host keys → HID),
  - `state_dir.rs` (the state directory saved finishes and environments are read from: a headless run's own private folder unless `SIMEE_STATE_DIR` names one, #1566; in tests a private folder for the process's API calls, given by `init()`, and none for the window's reads unless a test names its own folder, so no test reads the developer's; sim-api's `private_state_dir` removes one on drop and reaps those of gone processes; every read goes through it, #1565),
  - `view.rs`,
  - `main.rs` (state, actions, poll, tests).

  Headless `--snap` works in debug builds, and in release with the `tooling` feature (Rune's headless flags; off in the shipped build, +1.3 MB stripped): `cargo run --release --features tooling -- --snap /tmp/x.png --scene demo`. Scenes: demo, android, foldable, watch, tv, apple-watch, apple-tv, empty. On Linux it renders with Mesa's lavapipe.
- `website/` — the public site, a Rune app in web document mode and its own workspace (like
  `desktop/`): `content.rs` (the README sections and `docs/*.md` it publishes, link and anchor
  rewriting), `home.rs`, `docs.rs`, `devices.rs` (drawn from `sim-core`'s form factor matrix),
  `demos.rs` (live streams via `public/live.js`); `scripts/build.sh` writes `website/dist` (wasm
  plus each page's static HTML); deployed to Fly by `.github/workflows/website.yml`. `media/` is
  the live demo's MediaMTX relay on Fly (`website-media.yml`), fed by `scripts/live-demo.sh`. Its copy carries no number of its own:
  measured claims come from the README and docs. Docs: `website/README.md`.
- `xtask/` — `cargo xtask check [--quick|--all]`: `scripts/check.sh`'s steps as a Rust program that
  runs on every host, Windows included (no bash). `.github/workflows/windows.yml` runs it.
- `scripts/` — `brand.sh` (redraws `assets/brand/` from `sim_core::mark`), `desktop-app.sh` (the
  desktop as `simee.app` with its icon), `mediamtx.sh` (MediaMTX on free ports by hand), `mediamtx-fetch.sh` (the pinned, SHA-256-checked MediaMTX release: version and hashes live there; CI's `mediamtx` and macOS `lint-test` jobs run `simee-rtc`'s tests against it), `chrome-fetch.sh` (the same for the Chrome for Testing build `simee-whep-tests` plays streams in), `ci/` (the self-hosted Mac pool: `mac-pool-routing.sh` sends `lint-test` and `emu-desktop` to the owner's `simee-mac` runners or hosted macOS, `mac-queue-watchdog.sh` warns on a long queue, `mac-runner-lost.sh` warns when a job ended because its runner was stopped (#1662), `test-mac-pool.sh` tests them; the `self-hosted-mac` action readies and cleans a job there; docs/development.md "Self-hosted macOS runners"; `apt-install.sh`, every CI apt install with each download bounded and a slow Azure mirror dropped, #1716), `parity.sh`, `ios-matrix.sh` (every iOS feature on one device: the
  `docs/ios-versions.md` table), `automobile-harness.sh`, `automobile-farm.sh` (every device through
  one private AutoMobile daemon; `automobile-daemon.sh` starts, joins and stops it, and the
  harnesses join it through `AM_DAEMON_ENV`), `pf-shape.sh` (pf/dummynet, needs sudo);
  Android: `sign-run.sh` (the cargo runner: hypervisor entitlement), `sdk-shim.sh` (SDK overlay
  whose `emulator` is simee), `automobile-harness-android.sh`, `android-bench.sh`, `android-jank.sh` (frame pacing under
  launcher swipes), `net-bench.sh` (idle CPU with the NAT and link only, throughput through the NAT),
  `inspect-image.py` (what a system image expects of the board, unpacked without booting: fstab,
  modules, input names, vendor HALs), `tcg-bench.py` (an image under plain QEMU TCG with stock's
  disk layout: the software-mode CPU spike, no KVM or GPU needed).
- `docs/research/` — `network-shaping.md`, `audio-camera.md`, `swiftui-updates.md` (counting SwiftUI body evaluations; its sample app in `swiftui-updates/`); `docs/automobile-tool-matrix.md`.
  `docs/architecture.md` (layers, process model, shared logic, the conflict decisions),
  `docs/form-factors.md` (support matrix, profiles, inference, launching each kind, known gaps),
  `docs/ios-versions.md` (each feature on each iOS and tvOS runtime).
  Android: `docs/android.md` (status, provisioning, benchmarks, performance notes),
  `docs/reference/stock-board.md`, `docs/design/desktop-and-display.md`, `docs/roadmap-android.md`.

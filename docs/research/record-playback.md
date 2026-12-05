# Record, playback and timeline scrubbing

The owner's request (2026-11-30): "Research the ability to record video, device taps, device
audio, network, logs, perf data, every kind of event to be able to do record and playback.
Eventual goal is full timeline scrubbing of a device so a user can either do presentation demos or
engineering debugging".

This note covers four things:

- what simee already captures or streams, with each stream's source, clock and format (read at
  `195ef0cb`);
- what other tools do, with sources;
- the design questions: one clock, the container, the two kinds of playback, the scrubbing UI and
  the cost on a farm;
- a phased plan, with the API, CLI and MCP surface each phase adds.

The design this research led to, with the owner's decisions on #1031 applied, is
[design/record-playback.md](../design/record-playback.md).

Statements about simee's code come from reading it, at the path named. Statements marked
*(inferred)* are my reasoning and not something the code or a source says. Every external claim
carries its URL.

## Recommendation in short

- **One clock: the host's monotonic clock in nanoseconds.** That is Rust's `Instant` on macOS,
  which is `clock_gettime(CLOCK_UPTIME_RAW)`, the same counter as `mach_absolute_time`. Every
  stream is stamped on that clock when simee first sees it. Each stream also keeps its source
  clock where it has one: the guest boot clock, Unix ms, or the logcat wall time.
- **Android's guest clock maps exactly.** emu sets the guest's virtual timer offset to
  `mach_absolute_time()` at vCPU start, so guest counter = host ticks − that offset. The offset
  is a single number that emu can write into the recording.
- **Container: a recording is a directory, one file per track.**
  - **Video:** H.264 in fragmented MP4, one fragment per GOP, IDR every 1 s.
  - **Audio:** AAC or Opus in its own fMP4.
  - **Events:** one JSON-lines event log on the shared clock, plus an index file.
  - **Performance:** perf series stay in the perf store and are linked by `[t0, t1]`, like perf
    records today.
  - **Why not Matroska:** fMP4 survives a crash mid-write, and browsers play H.264 in it through
    MSE. MSE's WebM format lists no H.264.
- **Two playbacks, built in this order.**
  1. Presentation replay is pure rendering of the recorded tracks. It needs no device and is
     deterministic by construction.
  2. Re-driving a device replays inputs, and later network responses, into a live device from a
     known start. It is best-effort: timing, randomness, app state and the network are not
     simee's to control. emu snapshots don't work yet (`avd snapshot save` answers `KO`). iOS
     `clone` is the start point there.
- **Phase 1** is `record_start` / `record_stop`. It records video, simee-originated input, device
  events and logs of one device into one recording. The desktop plays it back with a scrubber and
  marker tracks. It adds no new capture technology: it reuses `sim-encode`'s loop with a muxer
  sink instead of a WHIP publisher, the method dispatcher as the input and event tap, and the
  existing log streams.

## 1. What simee can capture today, per stream

### Video

| Source | Where | Clock | Format |
| --- | --- | --- | --- |
| Android frames | emu's `display.sock`: `EMUF` header plus RGBA rows, or `EMUS` naming a slot of the shared ring `frames-<pid>-<n>.ring`, or `EMUM` an IOSurface over Mach (`crates/sim-core/src/stream.rs`) | **None in the record.** The header carries a `u64` frame number and sizes; the ring's slot header is `seq, frame, width, height, device_width, device_height, len`. A client stamps arrival with `Instant::now()` (`crates/sim-encode/src/android_frames.rs`, `at: Instant`) | RGBA, full size or downscaled by a whole factor; BGRA IOSurface with `-gpu metal`. `EMUO` records carry rotation changes |
| iOS frames | `IosSource` wraps the framebuffer IOSurface; `Display::watch_frames` posts `Instant::now()` on each frame callback (`crates/sim-encode/src/source.rs`) | host `Instant` at callback | BGRA IOSurface, zero-copy into VideoToolbox |
| Encoder | `sim-encode`'s loop (`stream.rs`, `pacing.rs`, `vt.rs`; `openh264.rs` OpenH264) | `PtsClock` turns each frame's captured `Instant` into a strictly increasing `pts: Duration` from the stream's origin (`pacing.rs`) | H.264 Annex B access units, SPS/PPS before every IDR, `keyframe_interval` 2 s by default (`config.rs`), 4 Mbit/s average and 8 Mbit/s ceiling, on-demand IDRs, idle heartbeat re-encodes |
| WHIP publisher | `sim-rtc` (str0m in RTP mode); `stream_start`/`stream_status`/`stream_stop` lease-held workers (`crates/sim-api/src/stream.rs`) | RTP timestamps from the encoder's PTS *(inferred from `publisher.rs`'s role; not traced line by line)* | RTP/H.264 (RFC 6184) to a WHIP server; nothing is written to disk |

There is no on-disk video recording in simee today. AutoMobile's `videoRecording` works against a
simee iOS device and produced an MP4: 1206x2622, 200 frames, 2.7 MB
(`docs/automobile-tool-matrix.md`). `screenrecord` inside the guest works on API 31 and 32
(`docs/android.md`). Measured encoder cost (`docs/streaming.md` "Encode cost", M3 Max,
2026-11-27):

- **iOS:** 2.7–4.2% of a core, plus 0.9–1.5% in `VTEncoderXPCService`.
- **Android:** 6.9–9.8%, mostly the ring copy.
- **Output:** 2.5–4.2 Mbit/s.

### Input

| Source | Where | Clock | Format |
| --- | --- | --- | --- |
| iOS HID | `sim_coresim::Hid::touch(at, phase)`, `button`, `key(usage, direction)` (`crates/sim-coresim/src/hid.rs`), driven by API methods (`tap`, `swipe`, `touch`, `key`, `type`, `button`, ...) and directly by the desktop (`desktop/src/keys.rs`, `ios.rs`) | none recorded; sent immediately | device points plus `Phase`; HID usages |
| Android, desktop | text lines on `display.sock`: `touch x y down\|move\|up`, `key NAME`, `wheel n` (`stream.rs`) | none recorded | screen pixels as the guest rotated its display |
| Android, console/API | the console's `touch`, `pen` and the API's methods reach emu's virtio-input (`crates/emu-vmm/src/virtio/input.rs`: `touch`, `pen`, `tap_key`, `pointer`, `send(Vec<InputEvent>)`) | none recorded | Linux `input_event` type/code/value batches |
| Gestures | `crates/sim-core/src/gesture.rs` plans a gesture into timed touch samples | offsets in the plan | samples (point, phase, time) |
| WHIP data channel | `simee-input` channel → the device's own input methods via `DisplayMap` (`crates/sim-api/src/stream.rs`) | none recorded | JSON events |
| MCP calls | `crates/sim-mcp/src/audit.rs`: one JSON line per tool call, arguments redacted, outcome, duration | wall time *(inferred from "how long it took"; the line's time field not checked)* | JSON-lines, rotated, 0600 |

What simee does not see: input that comes from inside the guest. Examples are AutoMobile's
accessibility-service gestures, `adb shell input`, and XCTest. A recording of "taps" built from
simee's paths alone misses them.

- **Android (inferred):** a guest-side `getevent -lt` would see every event that reaches the
  kernel, stamped on CLOCK_MONOTONIC. Events injected above the kernel (`InputManager`
  injection) never appear in `getevent`.
- **iOS:** no equivalent of `getevent` is known.

### Audio

| Source | Where | Clock | Format |
| --- | --- | --- | --- |
| iOS | `sim-audio`: a Core Audio process tap (macOS 14.2+) over the device's processes, in the Swift helper `native/simaudio.swift` (`audio_capture_start`/`stop`) | none kept: samples are appended to a buffer from the start of the tap | interleaved stereo float32 from the tap, written as a 16-bit stereo WAV on stop |
| Android | emu's virtio-snd (`crates/emu-vmm/src/virtio/snd.rs`): one output and one input PCM stream, buffers completed at the stream's nominal rate on the host clock | host clock pacing; not exported | guest PCM to the host's default output; no capture to a file today |

Today the Android route to a file is either a tap on emu's own process (the same `sim-audio`
mechanism, *inferred*), or a tee inside `snd.rs` where emu already holds every playback buffer.
The tee is cheaper and has the exact guest timing.

### Network

| Source | Where | Clock | Format |
| --- | --- | --- | --- |
| Flows | `sim-netshape`'s proxy and HTTPS inspection: `Exchange` → `Flow` with `started_ms` (Unix ms from `SystemTime`), `millis`, `ttfb_ms`, measured on `Instant` (`crates/sim-netshape/src/capture.rs`); `network_flows` | wall ms plus monotonic durations | method, URL, headers, status, bodies up to a per-body cap under a 64 MiB budget, in memory only |
| HAR | `network_har` (`har.rs`) | `startedDateTime` | HAR 1.2; credential headers `[redacted]` unless `reveal`; bodies only with `bodies` (`docs/mcp-safety.md`) |
| Sockets and bytes | `connections`, `traffic` (iOS libproc/nettop; Android kernel socket tables and per-uid counters, `crates/sim-api/src/android_net.rs`) | sampled on call | rows |
| Android NAT | emu's user-mode NAT behind virtio-net (`crates/emu-vmm/src/virtio/net.rs`, `src/net`) | — | every Ethernet frame passes through it; no pcap tap exists |

On Android, flows exist only while HTTPS inspection points the guest's global proxy at the
shaping proxy. Shaping itself goes through emu's console, which records no flows.

### Logs

| Source | Where | Clock | Format |
| --- | --- | --- | --- |
| logcat (live) | `logs {stream}`: one `adb logcat` per device into a 4 MiB ring, stopped after 30 s unread (`crates/sim-api/src/android_logs.rs`) | guest wall clock, ms (`threadtime`) | text lines |
| logcat (spool) | emu runs `logcat -f /dev/hvc1` in the guest and spools hvc1 to `<avd>/simee/logcat.txt`, rolled to `.1` (`apps/emu/src/instance.rs`) | guest wall clock in the line; emu sees each buffer arrive on the host and could stamp it *(inferred)* | text lines |
| console.log | `<avd>/simee/console.log`: the kernel console's critical lines and panics | kernel's own stamps, if any | text |
| iOS unified log | `logs`: `log show --style compact --last` or one in-device `log stream --style compact` (`crates/sim-api/src/ios.rs` ~3333) | host wall clock: simulator processes are host processes *(inferred)* | compact text lines |
| Crash reports | `crash_reports` (`sim-debug`, iOS); Android crashes appear in logcat's `crash` buffer | report time | `.ips` / text |

logcat can also print `epoch` and `monotonic` ("CPU seconds starting from the last boot") times
and `usec` precision (https://developer.android.com/tools/logcat). A recorder that asks for
`-v epoch,usec` or `-v monotonic,usec` avoids parsing local dates. `monotonic` maps onto the host
clock through the vtimer offset (§3.1).

### Performance

| Source | Where | Clock | Format |
| --- | --- | --- | --- |
| Perf store series | `sim_core::perf` (#664): `series/<device>/{raw,10s,1m}/<start>.seg`, one writer lock per device | Unix ms | Gorilla-style blocks: delta-of-delta timestamps, XOR'd floats, CRC-framed so a torn tail is cut (`perf/codec.rs`); raw 24 h, 10 s rollups 7 d, 1 min 90 d |
| Records | `records/<device>/<id>/manifest.json` plus an artifact (Perfetto trace, xctrace trace, hprof, memgraph), `records/index.jsonl` append-only, linked to series by `device` and `[t0, t1]` (`perf/record.rs`) | Unix ms | JSON manifest + artifact; 0700/0600 |
| Frame monitor | `frames`: emu's rollup over the console, stamped as the guest posts; iOS's from the framebuffer callback (`crates/sim-api/src/frames.rs`, `sim_core::frames`, "nanoseconds on this process's monotonic clock") | host monotonic ns | rollups |
| Series feed | `frames::install_series_sink` / `record_series` write each booted device's last interval, with the host's `host.load_per_cpu` beside it; `sim_api::StoreSink` writes them to the perf store. `simee serve` runs the pass only with `SIMEE_PERF_SAMPLE` set (1 to 10 s between passes; off by default, #1248) | Unix ms | metrics such as `frames.fps`, `frames.long`, `cpu.pct`, `mem.footprint` |
| `ui_updates`, memory | Android's Compose inspector agent and iOS's AttributeGraph trace or xctrace; `mem_*` tools; results kept as perf records (`ui_updates.json`) | window `[t0, t1]` | JSON reports, traces |
| Perfetto reader | `sim_core::perfetto` reads ftrace `print` and track events out of a trace | guest boot clock ns | protobuf |

`simee serve` is the one caller of `install_series_sink`, and only when `SIMEE_PERF_SAMPLE` is set: without it nothing records the series or `host.load_per_cpu`, and `perf_check` reads the load at the call. It is the seam where a recorder would also subscribe.

### Device events

None of these are logged as events today. Each is either a method call or a state that is polled.

| Event | Where it is visible |
| --- | --- |
| Rotation | the `rotate` method; Android's `EMUO` records on the display stream, which follow the guest's own rotation (from its log tags, `sim_core::rotation`) |
| Fold | `fold` method; `apps/emu/src/fold.rs` |
| Lifecycle | `boot`/`shutdown`/`park`/`unpark` methods; emu's running-instance advertisement (`emu-avd`, `Running`) |
| App launch, terminate, install | the methods `launch`, `terminate`, `install`; Android's `ActivityTaskManager` lines in logcat *(inferred)* |
| Crashes | `crash_reports`; logcat `crash` buffer |
| Network shape, location, appearance, status bar, ... | their methods |

All of these pass through one dispatcher, `sim_api::methods::dispatch` (`methods.rs` ~2107). That
makes it the cheapest single tap for "what simee did to the device", whichever surface asked:
CLI, socket, MCP, the desktop panel or the WHIP data channel.

## 2. Prior art

### Android Emulator

- Screen recordings capture video and audio. They are saved as WebM or GIF from Extended
  Controls' Record and Playback, or with
  `adb emu screenrecord start --time-limit N file.webm`
  (https://developer.android.com/studio/run/emulator-record-screen).
- The console offers:
  - `screenrecord`;
  - `avd snapshot list|save|load|delete`;
  - `automation record|stop-record|play|stop-play`, a macro of "device state changes and inputs";
  - `icebox track pid`, which snapshots automatically when an app crashes.

  The gRPC service adds `streamLogcat`, `streamAudio` and snapshot calls
  (https://developer.android.com/studio/run/emulator-console).
- Snapshots: one Quick Boot snapshot plus any number of named ones. Any change to the emulator,
  image or config invalidates them all. Snapshots are "not reliable" with software rendering
  (https://developer.android.com/studio/run/emulator-snapshots).

### Perfetto

- A trace is a linear sequence of `TracePacket`s, with the default clock BOOTTIME and
  `timestamp_clock_id` to override it. A dropped-data flag and compressed nested packets are part
  of the format (https://perfetto.dev/docs/reference/trace-packet-proto).
- Clock sync: producers emit `ClockSnapshot`s for custom clocks (IDs 64–127 per sequence, 128+
  global). `trace_processor` converts between clocks by searching the snapshot graph
  (https://perfetto.dev/docs/concepts/clock-sync). This is the model to copy: record each
  source's own clock plus snapshots that tie it to the host's.
- Track events cover slices, counters with units, and flows. Tracks are identified by UUID and
  can have parents (https://perfetto.dev/docs/instrumentation/track-events). Synthetic traces can
  be written by hand (https://perfetto.dev/docs/reference/synthetic-track-event).
- The UI imports Chrome JSON, logcat `threadtime` and Instruments XML onto one timeline
  (https://perfetto.dev/docs/getting-started/other-formats). The browser limit is about 2 GB, and
  the in-memory form is 2–4x the proto
  (https://perfetto.dev/docs/visualization/large-traces).
- Takeaway: Perfetto is the right **export** for the engineering view, since its UI is free and
  understands tracks. It is the wrong **primary** store for video and audio.

### Chrome DevTools

- The Recorder records user flows as typed steps with several selector strategies, exports JSON
  and Puppeteer, replays at reduced speeds, and can replay into the Performance panel
  (https://developer.chrome.com/docs/devtools/recorder/reference,
  https://developer.chrome.com/docs/devtools/recorder).
- The Performance panel has a screenshot per frame (a filmstrip), tracks, and custom tracks
  (https://developer.chrome.com/docs/devtools/performance/reference). Annotations are labels,
  links and time ranges saved inside the trace file
  (https://developer.chrome.com/docs/devtools/performance/annotations).
- Takeaway: record **semantic steps** next to raw coordinates, because replay is far more robust
  by selector. Markers belong in the recording file.

### Replay.io and rr: full determinism

- Replay.io records the runtime's nondeterministic inputs at libc, not the DOM, and computes
  everything at replay time. It reports about 3% overhead and about 1 MB/s. "Effective
  determinism" means the visible order of events must match
  (https://docs.replay.io/basics/time-travel/how-does-time-travel-work).
- rr records the kernel inputs of a Linux process tree, emulates a single core, and slows
  recording to at most about 1.2x on Firefox tests (https://rr-project.org/). It needs PMU
  counters, which most VMs lack
  (https://github.com/rr-debugger/rr/wiki/Building-And-Installing).
- QEMU record/replay (`-icount shift=auto,rr=record,rrfile=...`) logs inputs, network, audio
  input and clocks but not memory. Reverse debugging loads the nearest snapshot and replays
  forward (https://www.qemu.org/docs/master/system/replay.html). It depends on TCG's instruction
  counting.
- Takeaway: whole-machine determinism needs instruction counting. HVF and KVM don't give it, and
  emu runs on them, so simee's device re-drive will be **input-level**, not instruction-level.
  This is a structural limit, not a gap that will close *(inferred from the above)*.

### Session replay (Sentry, LogRocket)

- Sentry mobile pairs a view-hierarchy snapshot with a screenshot at 1 fps, only on change, and
  compresses them into video segments. Its default redaction masks all text and images
  (https://docs.sentry.io/product/explore/session-replay/mobile/). Android has PixelCopy and
  Canvas modes, and `onErrorSampleRate` buffers the 30 s before an error
  (https://docs.sentry.io/platforms/android/session-replay/).
- Sentry web uses rrweb DOM snapshots, with clicks, network, console and errors on one timeline
  (https://docs.sentry.io/product/explore/session-replay/web/).
- LogRocket never records password fields and redacts inputs by default. Elements can be marked
  private, and request and response bodies and headers can be stripped
  (https://docs.logrocket.com/docs/privacy).
- Takeaway: there are two features worth copying.
  - **Ring-buffer "keep the last N seconds" capture**, which makes always-on recording cheap.
  - **Redaction on by default for anything shared.**

### Xcode Instruments and simctl

- `xctrace record` runs a template or instruments against a device or simulator, with a time
  limit, into a `.trace` file. `xctrace export` gives a table of contents and XPath queries
  (https://keith.github.io/xcode-man-pages/xctrace.1.html; a third-party mirror of the man page).
  simee already drives it for `ui_updates`.
- `os_signpost` intervals and events appear as timeline tracks
  (https://developer.apple.com/tutorials/data/documentation/os/ossignposter.json).
- `simctl io recordVideo [--codec] [--display] [--mask] [--force] <file>`; output to stdout is no
  longer supported (https://developer.apple.com/forums/thread/694901).

### Test tools

- **Maestro:** `maestro record --local` renders an MP4 of a flow, and `startRecording` /
  `stopRecording` are flow commands
  (https://docs.maestro.dev/maestro-flows/workspace-management/record-your-flow.md,
  https://docs.maestro.dev/reference/commands-available/startrecording.md).
- **Appium:**
  - Screen recording defaults to 180 s. On iOS it records mjpeg at 10 fps
    (https://appium.github.io/appium.io/docs/en/commands/device/recording-screen/start-recording-screen).
  - The Inspector's Recorder turns actions into client code
    (https://appium.github.io/appium-inspector/latest/session-inspector/recorder).
- **AutoMobile** (https://github.com/kaeawc/auto-mobile):
  - `videoRecording`:
    - On Android it records a VirtualDisplay through MediaCodec; on iOS it uses
      `simctl io recordVideo`.
    - Recordings go to an archive with SQLite metadata
      (https://kaeawc.github.io/auto-mobile/design-docs/mcp/observe/video-recording; seen only in
      a search snippet, since the page returned 404 when fetched).
  - `recordToolCalls`/`exportPlan`: tool calls become a plan.
  - `recordDeviceGestures`: Android only (`docs/automobile-tool-matrix.md`).
- Takeaway: a simee recording should export its input track as **an AutoMobile plan**, so a demo
  becomes a test.

### Capture tools and other device clouds

- **OBS** recommends MKV because a crash does not corrupt it. Since 30.2 it offers Hybrid MP4,
  which combines "fault-tolerance of fragmented MP4" with wide compatibility, plus chapter
  markers (https://obsproject.com/kb/standard-recording-output-guide,
  https://obsproject.com/blog/obs-studio-30-2-release-notes).
- **Firebase Test Lab** keeps video, logs and screenshots; performance metrics come from
  physical devices only
  (https://firebase.google.com/docs/test-lab/android/analyzing-results).
- **BrowserStack** keeps video, HAR and logs; no single synchronized timeline is documented
  (https://www.browserstack.com/docs/app-automate/appium/debug-failed-tests/app-performance).
- **RERAN** replays `getevent` captures with a native binary. It reports 86 of the top 100 apps
  replayed at about 1% overhead (https://github.com/lorenzogomez/RERAN,
  https://www.cs.ucr.edu/~neamtiu/pubs/icse13gomez.pdf). `getevent -lt` stamps events on
  CLOCK_MONOTONIC (https://source.android.com/docs/core/interaction/input/getevent).
- Gap: none of these tools puts video, input, network, logs and performance on one scrubbable
  clock for a simulator *and* an emulator. Firebase and BrowserStack keep the artifacts side by
  side; Perfetto and Instruments do the timeline but not the video. That combination is the
  opening.

## 3. Design questions

### 3.1 One clock

**Choice: host monotonic nanoseconds, the "recording clock", with t=0 at `record_start`.**

- **Host clock:**
  - On macOS, Rust's `Instant` is `clock_gettime(CLOCK_UPTIME_RAW)`
    (https://doc.rust-lang.org/std/time/struct.Instant.html). `man clock_gettime` on macOS 26.6
    says CLOCK_UPTIME_RAW does not advance during sleep and equals `mach_absolute_time()` after
    conversion.
  - On Linux it is `CLOCK_MONOTONIC`.
  - `Instant` is opaque across processes. The recorder should therefore read the raw clock and
    write integers, through one helper in `sim-core`. It must stay free of `unsafe` there (AGENTS.md),
    so it would use a safe wrapper such as `rustix`'s `clock_gettime` *(to check: whether
    `rustix` exposes `CLOCK_UPTIME_RAW` on Darwin)*.
- **Android guest clock:**
  - emu starts each vCPU with `hv_vcpu_set_vtimer_offset(host_ticks())`, where `host_ticks()` is
    `mach_absolute_time()` (`crates/emu-vmm/src/hv/hvf.rs` ~147, `crates/emu-hvf/src/hv.rs`
    ~402). So guest CNTVCT = host ticks − offset, the same on every vCPU.
  - emu can publish that offset once (in the running-instance file or on the console). Every
    guest-clock stamp then converts exactly: getevent and logcat `monotonic`, Perfetto BOOTTIME,
    and the frame monitor's guest post times.
  - *(Inferred)* The guest kernel's CLOCK_MONOTONIC derives from the arch counter, but its zero
    is not counter zero. Calibrate once per recording with a Perfetto-style clock snapshot: read
    guest `CLOCK_MONOTONIC` and the host clock together (for example a timestamped shell
    `date`/uptime read over adb, bracketed by host times on both sides), and keep the pair.
  - Guest suspend (BOOTTIME vs MONOTONIC) is rare on an emulator but should be recorded.
  - KVM on Linux needs its own offset story.
- **iOS:** simulator processes are host processes, so the unified log, signposts, nettop and the
  frame callback are already on host clocks. Only wall-clock text (the `log` compact style) needs
  a wall↔monotonic snapshot.
- **Wall clock:** the perf store, flows and HAR use Unix ms. The recording stores one
  `(monotonic_ns, unix_ns)` pair at start and one per minute, as Perfetto's clock snapshots do.
  Converting between them is then a lookup, not a guess. NTP slews show up as a drift between
  snapshots.
- **A/V alignment:**
  - Video PTS = the frame's arrival on the host clock. Arrival is later than guest presentation
    by display-server latency (frame copy, socket).
  - emu could put the guest present time into the `EMUF`/`EMUS` header or the ring slot. Slot
    headers are 64 bytes with spare room after `len`, which would make the stamp exact
    *(protocol change; needs a version bump)*.
  - Audio PTS = virtio-snd buffer completion time in emu, on the host clock.
  - Tolerance for lip-sync is tens of ms, so arrival stamping is acceptable for phase 1 and the
    present-time stamp is for later.
- **Input alignment:** stamp input when simee *sends* it, and record when it *landed* where that
  is known: emu's virtio-input `send`, or the HID call's return. Keep the method-call span too,
  so `swipe` shows as a range.

### 3.2 Container and storage

**Layout: one recording is one directory.** It lives under
`~/.simee/recordings/<device>/<id>/` with modes 0700/0600, as the perf store's records are.

```text
manifest.json          id, device (platform, form factor, runtime), t0 (monotonic ns, unix ns),
                       clock snapshots, guest vtimer offset, tracks, redaction state, markers
video.mp4              fragmented MP4, H.264, one moof+mdat per GOP
audio.mp4              fragmented MP4, AAC-LC or Opus (optional)
events.jsonl           one event per line: {"t": ns, "track": "...", "type": "...", ...}
events.idx             every Nth event's (t, byte offset), for seeking without a full scan
logs/<source>.txt      raw log lines as captured (events.jsonl holds their t and offsets)
network.har            flows as HAR at stop (redacted unless asked), plus flow events in events.jsonl
thumbs/                optional 1 fps JPEG strip for the scrubber
```

- **Video: fMP4 over Matroska.**
  - MSE's ISO BMFF format needs `ftyp`+`moov` (with `mvex`), then `moof`+`mdat` segments
    starting at random access points (https://www.w3.org/TR/mse-byte-stream-format-isobmff/).
  - MSE's WebM format lists VP8/VP9 and Vorbis/Opus only, not H.264
    (https://www.w3.org/TR/mse-byte-stream-format-webm/). The website therefore needs fMP4 for
    H.264.
  - Fragmented output "is decodable even if the writing is interrupted"
    (https://ffmpeg.org/ffmpeg-formats.html). That gives the crash safety OBS gets from MKV.
  - AVFoundation plays MP4 natively *(inferred)*.
  - Writing a minimal fMP4 muxer (file type, movie, movie-extends, movie-fragment and media-data boxes) is a few
    hundred lines of pure logic. It belongs in `sim-core` with unit tests, as Annex B handling
    does in `sim-encode`. The encoder's output is Annex B, so the muxer converts to
    length-prefixed AVC samples with an `avcC` from the first IDR's SPS/PPS.
- **Seek index:**
  - fMP4 seeks by scanning `moof` headers, or by `sidx`/`mfra` written at stop. A tiny
    `video.idx` sidecar (IDR pts → byte offset) is simpler and survives a crash.
  - Matroska's Cues are the equivalent and SHOULD index every keyframe
    (https://www.matroska.org/technical/cues.html).
- **Keyframe interval:**
  - The stream default is 2 s (`config.rs`), and Apple's HLS spec says IDRs SHOULD come every
    2 s (https://developer.apple.com/documentation/http-live-streaming/hls-authoring-specification-for-apple-devices).
  - Scrubbing decodes forward from the previous IDR, so the cost of a seek is at most one GOP of
    decoding. That is at most 60 frames at 30 fps, which a hardware decoder clears in well under
    a frame time *(inferred; measure)*.
  - Recommend a 1 s GOP for recordings: IDRs are about 40–65 KB against a 4 Mbit/s stream, so
    halving the interval costs roughly +10–15% size *(inferred from `docs/streaming.md`'s IDR
    sizes; measure)*.
  - The HLS spec also asks for I-frame-only renditions for scrubbing; a 1 fps thumbnail strip is
    the cheap equivalent for the hover preview.
- **Recording bitrate:** a recording does not need live-stream bitrates. Device screens are mostly
  static, the encoder already re-encodes idle frames only as heartbeats, and the encoder is
  VBR-capped.
- **Size per minute** *(arithmetic, not measured)*:

  | Track | Size per minute |
  | --- | --- |
  | Video at the measured 2.5–4.2 Mbit/s while swiping | 19–31 MB |
  | Video, a mostly idle screen | far less; needs a measurement in `docs/benchmarks.md` before any claim |
  | Audio, AAC 128 kbit/s | ≈ 1 MB |
  | Audio, raw 48 kHz s16 stereo PCM | 11.5 MB |
  | Events, logs and network | usually < 1 MB, but logcat on a busy device can be several MB |

- **Events format: JSON-lines** over the alternatives.
  - Perfetto protobuf would need a writer and protobuf bookkeeping. Its virtue is the UI, which an
    export gets anyway.
  - The perf store's Gorilla blocks are built for numeric series, not heterogeneous events.
  - JSON-lines is append-only, crash-tolerant (a torn last line is skipped, as
    `records/index.jsonl` already does), greppable, and trivially redacted.
  - Numeric samples stay in the perf store, which already holds them and serves `perf_series`
    by `[from, to]`. The recording links to them by device and window, as perf records link
    today.
  - Exports produce Perfetto: synthetic track events plus the clock snapshots, so the
    engineering view opens in ui.perfetto.dev.
- **Retention:** recordings follow the perf store's retention model, with a size cap per device
  and oldest-first pruning. An "always-on last N seconds" mode keeps the video in a ring of GOP
  fragments and the events in a ring. On a crash or a marker it flushes the last N seconds to
  disk, as Sentry's `onErrorSampleRate` does.

### 3.3 Two kinds of playback

**(a) Presentation replay: no device.**

- The viewer draws video frames by PTS and overlays the event tracks:
  - touch indicators at recorded coordinates (the window-drawn circles that
    `docs/research/presentation-mode.md` proposes);
  - key captions;
  - log and network panes scrolled to the playhead;
  - perf series as sparklines under the scrubber.
- Deterministic by construction: it only renders recorded data.
- Variable speed, step by frame and step by event come for free.
- Exports: an MP4 with burned-in touches, a GIF or WebM clip of a range, a Perfetto trace, a HAR,
  and an AutoMobile plan from the input track.

**(b) Re-driving a live device.**

- **Start point:**
  - **Android:** emu snapshots are not available. `avd snapshot save|load` answers stock's
    unsupported-graphics `KO`, because the gfxstream renderer refuses `stream_renderer_snapshot`
    (`docs/roadmap-android.md` ~67–77). Until that lands, start points are app-level:
    - a fresh boot from a golden AVD (`emu-avd`'s `golden.rs`, `clone.rs`);
    - `clear_container` / an app reinstall;
    - `prefs_write` to seed state.
  - **iOS:** `clone` of a shut-down device gives a byte-identical data directory; boot it and
    replay.
  - The manifest records which start point was used, so a replay can recreate it.
- **What replays:**
  - recorded input with its relative timing, in device coordinates (rotation from the recording's
    events);
  - device events (rotate, fold, location, network shape, appearance) at their times;
  - optionally semantic steps (AutoMobile plan) instead of coordinates, so layout differences
    don't derail it.
- **Network:**
  - replaying responses needs the shaping proxy to serve recorded flows by request match
    (method, URL, body hash), as a mock. HTTPS inspection already terminates TLS with simee's CA,
    so the serving half exists.
  - Certificate-pinned hosts can't be replayed, the same limit inspection has.
  - This is a later phase.
- **Determinism limits** (state them plainly in the UI):
  - **Timing:** a CPU-loaded host or a slower first frame shifts when the app is ready. Replay
    should wait for the next input's precondition rather than the wall time. Candidates:
    `wait_idle`/`settle`, and frame stability from the frame monitor. A "strict timing" mode
    keeps the original gaps.
  - **Randomness:** app RNGs, animation timing, ASLR-ordered hash maps and server state are
    beyond simee. emu feeds the guest's rng from host entropy (`sim_core::entropy`); seeding it
    from the recording makes the *guest* rng repeatable from a cold boot only *(inferred)*.
  - **Clocks:** apps read wall time. Replaying with the recorded time would need a guest clock
    offset (Android: the RTC/PL031 `crates/emu-vmm/src/devices` and NTP off) *(inferred)*. iOS
    simulator apps read the host clock directly, so time can't be shifted without injection.
  - **Network:** live servers differ. The mock fixes the responses the recording captured and
    nothing else.
  - **Input outside simee:** guest-injected gestures aren't in the recording (§1).
- **Divergence:** replay compares checkpoints and marks the first mismatch on the timeline.
  Checkpoints are a screenshot hash or perceptual diff at each recorded input, or the
  accessibility tree where available. This turns re-drive into a regression check.

### 3.4 Scrubbing UI

- **Desktop (Rune)** gets a Recordings pane in `registry.rs` and a player view.
  - **Video:** the player decodes with VideoToolbox. `sim-encode`'s `vt.rs` already has a
    `Decoder` used to check encoder output, so it can feed a texture on macOS. Linux needs a
    software H.264 decoder: OpenH264 decodes too *(inferred; check the crate)*.
  - **Tracks, top to bottom:**
    - video thumbnails;
    - input (taps as dots, swipes as ranges);
    - device events;
    - app lifecycle;
    - network (flows as ranges, colored by status);
    - logs (density, errors marked);
    - perf (fps, long frames, CPU, memory from `perf_series`);
    - markers.
  - **Interaction:**
    - Hovering a track shows the item.
    - Clicking seeks.
    - Ranges select a window, and "export range" writes a clip, HAR or Perfetto trace for it.
    - Keyboard: space, frame step, event step, and J/K/L.
  - **Markers:** added live (a hotkey or the API's `record_mark`) or afterwards; stored in the
    manifest. Chrome stores annotations in the trace the same way
    (https://developer.chrome.com/docs/devtools/performance/annotations).
- **Web (website):**
  - **Playback path:** the live demo already plays H.264 in the browser (`website/public/live.js`,
    WHEP). Recorded playback uses MSE with fMP4 segments, or WebCodecs with our own demuxer;
    WebCodecs has no demuxer and needs a key chunk after a flush
    (https://developer.mozilla.org/en-US/docs/Web/API/WebCodecs_API). The tracks render from
    `events.jsonl` in the same layout.
  - **Publishing:** a published recording is a static bundle: manifest, segments, events. It is
    always redacted.
- **Redaction:**
  - Redaction is on by default for anything that leaves the host (export, publish, web) and off
    for local engineering playback. That follows `docs/mcp-safety.md`: credential headers are
    `[redacted]` without `reveal`, bodies only with `bodies`, and the audit log's key and
    in-string rules.
  - Apply the same redactor to log lines and network flows at export. Recording raw locally keeps
    debugging possible, and the manifest says what was redacted.
  - Video can't be redacted after the fact without OCR. The presentation answer is rectangles
    masked at export: drawn by the user, or taken from the accessibility tree's secure text
    fields *(inferred)*. Sentry masks everything by default for the same reason
    (https://docs.sentry.io/product/explore/session-replay/mobile/).
  - MCP: reading a recording's network bodies or unredacted logs is not a read; it needs the same
    confirmation as `network_flows {reveal}`.

### 3.5 Performance budget on a farm

Recording must not move what the farm sells: density and settle time (the owner's priority).

- **Video:**
  - **iOS** costs about 3–4% of a core in-process plus 1–1.5% in `VTEncoderXPCService`.
  - **Android** costs 7–10% at full size, mostly reading the ring.
  - The `EMUM` IOSurface path (`-gpu metal`) avoids the copy. A recorder should prefer it.
    `max_size` 1280 halves encode latency (`docs/streaming.md`).
  - Hardware encoder sessions are a shared, finite resource *(inferred; VideoToolbox's session
    limit per host is not documented here)*. Many devices recording at once need a measured
    ceiling, and a fallback to 1 fps thumbnails per device.
- **Audio:** a process tap per device, or the virtio-snd tee, which costs a memcpy of PCM.
- **Logs:** one `adb logcat` process per Android device. Alternatively, emu's existing hvc1 spool
  can be read with no adb at all, which is cheaper.
- **Network:** inspection decrypts. Leave it off unless asked; flows without bodies are cheap.
- **Events:** negligible: a line per method call.
- **What to measure**, under `scripts/bench/` with the quiet-host protocol, rows in
  `docs/benchmarks.md`:
  1. Frame pacing of the recorded device with recording on vs off: `frames` p95 frame interval
     and long frames during `scripts/android-jank.sh`'s swipes, and its iOS equivalent.
  2. Host CPU per recording device (encoder process plus `VTEncoderXPCService`) at idle and while
     swiping, full size and 1280.
  3. Farm density: devices booted and settled with every device recording, against the
     `farm_ceiling` without recording.
  4. Settle time of a device that is recording from boot.
  5. MB per minute idle and active, per track.
  6. Seek latency in the player: click to frame shown, p50/p95, at 1 s and 2 s GOPs.
  7. A/V and input skew: a scripted tap on a screen that flashes where it's touched, measuring
     event t against the first changed frame.

## 4. Phased plan

**Surface rule:** each capability is a `sim-api` method first, then a CLI subcommand. It is an MCP
tool automatically, with new parameter names typed in `schema.rs` and `docs/mcp.md`'s table
updated. `record_start` returns immediately with an id, so it is not a task. `record_export` and
`record_replay` run for many seconds and go in `tools::LONG_RUNNING`.

### Phase 1: video, input, events and logs in one recording, played in the desktop

- **API:**
  - `record_start {device, video?: {fps, max_size, keyframe_s}, logs?: bool, lease_s?}` → `{id}`.
    A worker like `stream_start`'s with a lease: `record_status` renews it, so a crashed client
    doesn't record forever.
  - `record_stop {id}` → manifest.
  - `record_mark {id, label}`.
  - `record_status {id}`.
  - `recordings {device?}`.
  - `recording {id}`.
  - `recording_delete {id}`.
- **Video:** `sim-encode`'s loop with a new sink that writes fMP4. The fMP4 writer is a pure module
  in `sim-core`, with tests that parse its own boxes. Use a 1 s GOP.
- **Events:** a recorder hook in `methods::dispatch`. Every input and device method on the
  recorded device is appended with its start and end on the recording clock. Arguments are
  stored raw locally and redacted on export.
  - Desktop input on iOS (direct `Hid`) and Android (`display.sock` lines) also goes through the
    hook: the desktop calls the recorder alongside sending.
  - `EMUO` rotation records go in as events.
- **Logs:**
  - Android: `adb logcat -v epoch,usec`, or the hvc1 spool stamped on arrival.
  - iOS: `log stream --style ndjson` or compact *(check which styles `log stream` supports on
    each runtime)*, stamped on arrival.
- **Desktop:** a Recordings pane, a player with the video, a scrubber, and the input, event, log
  and marker tracks.
- **CLI:** `simee record start|stop|mark|status|ls|show|rm`.
- **Measure:** rows 1, 2, 5 and 6 above, before the PR merges.

### Phase 2: perf, audio, network, export

- **Perf track:** the player reads `perf_series` for the device over `[t0, t1]`. Install the series
  sink while recording, so recording always has 1 s series (the sink has no caller today).
- **Audio:**
  - iOS: the `sim-audio` tap writes Opus/AAC in fMP4. The PCM is timestamped from the tap's
    host time rather than buffered from start.
  - Android: a virtio-snd tee in emu written to `<avd>/simee/`, read by the recorder.
- **Network:** flows as events plus `network.har` at stop, when inspection is on.
- **`record_export {id, format: mp4|clip|perfetto|har|automobile_plan, range?, redact?: true}`**,
  a task. Perfetto export writes track events plus clock snapshots.
- **Guest clock:**
  - emu publishes its vtimer offset (console `simee clock` or the running file).
  - The recorder snapshots guest MONOTONIC against host time.
  - Guest-stamped sources (logcat `monotonic`, Perfetto, getevent) align to the frame.

### Phase 3: always-on ring capture and the web player

- `record_start {ring_s: 60}`: keep the last N seconds in memory or a ring on disk, and flush on
  `record_mark`, a crash seen in logs, or a `perf_check` breach. A breach already becomes a
  `budget_breach` record; it would gain a clip.
- The website's player: MSE/WebCodecs over fMP4 and the events, for published (redacted)
  recordings. Publishing is an explicit export.
- Export-time video masks (user rectangles; secure fields from the accessibility tree).

### Phase 4: re-drive

- `record_replay {id, device, start: clone|golden|current, timing: adaptive|strict, network:
  live|mock}`, a task.
  - It replays input and device events.
  - Adaptive timing waits for `wait_idle` or frame stability between steps.
  - Divergence checkpoints (screenshot hash or perceptual diff) are marked on a new recording of
    the replay.
- Network mocking from recorded flows through the shaping proxy.
- Start points: iOS `clone`; Android golden AVDs now, emu snapshots once gfxstream snapshot
  support exists (`docs/roadmap-android.md`).
- Capture guest-originated input on Android with `getevent -lt` *(evaluate its cost)*.

### Not proposed

- **Instruction-level determinism (rr, QEMU icount):** HVF and KVM don't count instructions, and
  rr needs a PMU most VMs lack. Re-drive stays input-level.
- **Perfetto protobuf as the primary event store:** export only.

## Open questions for the owner

1. Should recording be per device only, or one recording across several devices (farm runs,
   Wear plus phone pairs)? The clock design allows the latter; the UI would need stacked videos.
2. Raw local recording with redaction on export, or redaction at record time for demos too?
3. Are published recordings on the website in scope, or local only?
4. Should replay's adaptive timing default to AutoMobile's semantic steps when a plan is
   available?

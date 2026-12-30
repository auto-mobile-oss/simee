# Camera feed v2: IOSurfaces across the simulator boundary (#679)

The iOS camera feed (`crates/sim-camera/src/feed.rs`) sent every frame as BGRA bytes over a Unix
socket to the shim inside the app (`shims/ios-camera/hooks.m`), which read them into its own
IOSurface-backed `CVPixelBuffer`. This spike asked whether the surface itself can cross from the
host process into a simulator app's process, and whether that measures a win. It can, and it does:
protocol 2 now hands each frame across as an IOSurface, and protocol 1 stays for old shims and for
readers that want bytes.

Spike run 2026-11-29 on an Apple silicon MacBook (16 CPUs, macOS 26 / Darwin 25.6, Xcode 27.2), an
iPhone 17 simulator on iOS 27.2. The host was shared with other lanes (load 8 to 21 on 16 CPUs,
other simulators and emulators running): `scripts/bench/quiet.sh check` refused it, so these are
spike numbers, not rows for `docs/benchmarks.md`.

## Which handoff works

Probes: a host program and a simulator program (`xcrun simctl spawn`, the device's launchd_sim
namespace, as apps run).

| Handoff | Result |
| --- | --- |
| Global IOSurface ID (`kIOSurfaceIsGlobal`, `IOSurfaceLookup`) | Works: the simulator process read the host's 1280x720 surface by ID. Deprecated since macOS 10.11, and a global surface can be looked up by any process on the host. |
| Non-global ID (`IOSurfaceLookup`) | Fails: no surface, as documented. |
| Host-registered bootstrap name (`bootstrap_register` on the host) | Fails: launchd_sim doesn't fall back to the host's namespace (`bootstrap_look_up` = 1102, unknown service). |
| `bootstrap_register` inside launchd_sim | Fails: kern failure (5). |
| **Name checked in inside the device, looked up from the host** | **Works.** The simulator process calls `bootstrap_check_in` on a fresh name (launchd_sim makes it, as the host's launchd does for `sim_coresim::SurfaceInbox`); the host finds it with `-[SimDevice lookup:error:]` (already used for `PurpleWorkspacePort`) and sends `IOSurfaceCreateMachPort` rights to it; the app's `IOSurfaceLookupFromMachPort` gives the same surface (same ID, same pixels). |

The last one is what protocol 2 uses: no deprecated API, the surface is reachable only through the
right simee sends, and the simulator service gives the host the device's namespace.

`IOSurfaceIsInUse` on the host is true from the moment the port is sent (the right in flight) until
the receiver has freed the right and every `CVPixelBuffer` it made of the surface. So a sender that
writes only surfaces not in use never writes one an app is reading: `sim_coresim::SurfaceRing` relies
on that.

It is false again well within one frame of the app letting go (#3279). `camera-feed-v2/release.sh`
sends 610 frames at 30 fps through a ring of 8 while the simulator process keeps the newest 1, 3 or 7
buffers, and the host polls every 0.5 ms (an iPhone 17 on iOS 27.2, 2026-12-26, 1-minute load 26 to
35, 3 runs each):

| Buffers kept | Release seen by the host, p50 | p95 | Slowest of about 1,790 | Frames dropped |
| --- | --- | --- | --- | --- |
| 1 | 0.14-0.16 ms | 0.8-1.2 ms | 6.3 ms | 0 |
| 3 | 0.15-0.17 ms | 0.8-1.2 ms | 8.0 ms | 0 |
| 7 | 0.15-0.17 ms | 0.8-1.0 ms | 3.5 ms | 0 |

A frame lasts 33 ms, so a ring of 8 always has a surface for an app that keeps up to 7. An app that
keeps all 8 gets no new frame until it lets one go. (This page used to say about 0.5 s, which was how
often the first probe looked.)

The same probe on a simulator in its own device set (`simctl --set`) hands its surfaces over the same
way: 0 dropped in 3 runs of 610, slowest release 10.8 ms, while the host was busy booting it (load 306
to 403).

## Numbers: the transport alone

`docs/research/camera-feed-v2/run.sh <udid>`: a host sender serves one simulator receiver at 30 fps,
310 frames (10 warm-up). The receiver does what the shim does: v1 reads the bytes into a pooled
IOSurface-backed `CVPixelBuffer`; v2 receives the port and wraps the surface in a `CVPixelBuffer`.
CPU is each process's `getrusage` per frame; latency is from the sender starting the frame to the
receiver holding the buffer (`mach_absolute_time`, one clock for host and simulator). Median of 3
rounds, range in brackets.

| 1280x720 | Sender CPU/frame | Receiver CPU/frame | Latency p50 | Latency p95 |
| --- | --- | --- | --- | --- |
| v1: socket, default buffers (today) | 2391 µs (2293-2438) | 4274 µs (4245-4487) | 8.8 ms (8.6-9.0) | 10.4 ms |
| v1 with 4 MiB socket buffers | 468 µs (450-481) | 1196 µs (1173-1209) | 1.4 ms (1.3-1.6) | 2.7 ms |
| **v2: copy into a pooled surface, send its port** | **98 µs (97-101)** | **526 µs (521-531)** | **1.0 ms (1.0-1.0)** | **1.3 ms** |
| v2 from a source that is already a surface | 24 µs (22-25) | 513 µs (480-549) | 0.9 ms (0.8-1.1) | 1.3 ms |

| 1920x1080 | Sender CPU/frame | Receiver CPU/frame | Latency p50 | Latency p95 |
| --- | --- | --- | --- | --- |
| v1: socket, default buffers (today) | 3786 µs (3685-3818) | 4829 µs (4555-4860) | 8.6 ms (8.5-8.9) | 10.7 ms |
| v1 with 4 MiB socket buffers | 954 µs (947-1012) | 2219 µs (2004-2357) | 2.5 ms (2.3-2.7) | 3.2 ms |
| **v2: copy into a pooled surface, send its port** | **196 µs (185-198)** | **525 µs (493-535)** | **1.1 ms (1.0-1.3)** | **2.0 ms** |
| v2 from a source that is already a surface | 24 µs (21-25) | 486 µs (409-528) | 0.8 ms (0.7-1.0) | 1.2 ms |

At 1080p30 that is 11.4% of a core for sender and receiver on v1 today, 2.2% on v2. The v1 cost is
mostly the socket's 8 KiB default buffers (`net.local.stream.sendspace`): about a thousand
`write`/`read` pairs per 1080p frame. Larger buffers recover much of it, and v2 is still 2-4x
cheaper again and about half the latency. v2's receiver cost doesn't grow with the frame (it never
touches the pixels); its sender cost is the one copy from the frame's bytes into the surface.

## Numbers: in the app

The simee server (a debug build) serving `pattern:testcard` at the feed's 720x960@30 to
`CameraFixture.app` through the device-wide injection, protocol 2 against protocol 1
(`SIMEE_CAMERA_PROTOCOL=1` in the launch environment), CPU over 10 s after 3 s, 3 rounds each:

| | Server | App |
| --- | --- | --- |
| Protocol 1 (bytes) | 14.8% of a core (14.7-15.0) | 12.8% (12.1-13.3) |
| Protocol 2 (surfaces) | 10.0% (10.0-10.0) | 6.5% (6.3-6.5) |

Both delivered 30-31 fps with the test card's frame number matching the feed's on every frame.
The server's share includes drawing the test card (unoptimized: debug build), the same in both.

## What was built

- **Protocol 2** (`sim_camera::feed`): a hello of version 2, then the Mach name the shim checked
  in; the feed replies `SIMA` with the transport it chose. Surfaces: each frame is a Mach message
  (id `SIMF`) with the surface's port and the 32-byte frame header, and the socket only says who is
  still there. Bytes: as protocol 1, when the feed has no `SurfaceLink` or the link can't find the
  name. A version-1 hello is served as before, so old shims work unchanged; a new shim facing a
  feed of protocol 1 only (it closes on the version-2 hello) connects again with version 1
  (checked on the device against a protocol-1-only feed).
- `sim_camera::feed::SurfaceLink` / `SurfaceSink`: traits, so `simee-camera` (which emu links)
  still links no IOSurface. `Feed::serve_with` takes one.
- `sim_coresim`: `Device::look_up_port` (the device namespace's lookup), `SurfaceOutbox::
  from_send_right` and `send_frame` (a full queue drops the frame, a dead port is an error),
  `Surface::write_bgra` and `in_use`, and `SurfaceRing` (8 surfaces: the newest the shim keeps,
  the one an app holds, an app's own queue, those in flight; all held drops the frame).
- `sim-api`: a simulator's feed (keyed by UDID) gets the iOS backend's link; Android camera feeds
  (emu reads them) stay bytes.
- The shim checks a fresh name in once per process, asks for surfaces, takes messages only from
  the feed's process (the audit trailer against the socket's `LOCAL_PEERPID`), wraps each surface
  in a `CVPixelBuffer` (which keeps it in use until the app lets go), and frees queued frames when
  it stops. `SIMEE_CAMERA_PROTOCOL=1` asks for bytes.

## Recommendation

Keep protocol 2 as the default for simulators: against today's socket it cuts the transport's CPU
(sender plus receiver) about 11x at 720p and 12x at 1080p and the latency about 8x; against a
socket with tuned buffers, 3-4x and 1.5-2x. The surface is the buffer the app gets. Next, in order
of value:

1. **Zero copies from AVFoundation** (the issue's original aim, #335): a webcam or `video:` frame
   already arrives in an IOSurface-backed `CVPixelBuffer`; sending that surface when its size
   matches the reader's (the "already a surface" rows: 24 µs/frame) removes the remaining copy
   on the host. That needs a frame type that can carry a retained `CVPixelBuffer` through the hub,
   behind a macOS-only path, since `simee-camera` links no IOSurface.
2. **Bigger socket buffers for protocol 1** (a few lines in `feed.rs` and the shim): readers that
   stay on bytes (emu's `feed:` source, an old shim) get about 4x
   cheaper frames.
3. Devices of another device set (`--set`) got bytes, the link opening the default set. Done (#3279):
   the link opens the set the device's data directory is in.

## Limits

- The numbers are from a busy shared host, not the quiet-host protocol; re-run `run.sh` on a quiet
  host before quoting any of them in `docs/benchmarks.md`.
- Only iOS 27.2 was probed. `-[SimDevice lookup:error:]` and `bootstrap_check_in` in launchd_sim
  are old and widely used (Xcode's own tools), and a device where either is missing gets bytes, but
  older runtimes weren't run.
- Memory: the ring holds up to 8 surfaces per reader (`CAMERA_SURFACES` in `sim-api`'s
  `ios.rs`), so host IOSurface memory per reader is bounded at 8 x w x h x 4 bytes, about 66 MB at
  1080p. Steady state is 2-3 surfaces (the one the shim keeps plus those in flight); more are made
  only while an app holds buffers. docs/farm.md "Linked cameras" says the same for farm sizing.
- The feed sends surface messages only to names starting `dev.simee.camera.` (the names the shim
  checks in); any other name gets bytes, so a process in the device can't point the feed at
  another process's service.
- The shim falls back to bytes (once per process, logged) when 5 surfaces in a row can't be used
  (no lookup, or no `CVPixelBuffer` from it), and when it can't read the feed's pid
  (`LOCAL_PEERPID`): it never takes surfaces from an unknown sender.
  `SIMEE_CAMERA_TEST_UNUSABLE_SURFACES=1` forces the first case for testing.
- A feed that closes before replying to a version-2 hello is taken as protocol 1 only, for the rest
  of the process: a feed stopped or a server restarted mid-handshake also leaves that app on bytes
  until it relaunches. It keeps working, at protocol 1's cost.
- A shim that stops reading while its queue holds frames keeps up to five surfaces of that
  connection in use until it frees them (it does when it stops) or exits.

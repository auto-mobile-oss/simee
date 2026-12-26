# Camera sources

`crates/sim-camera` (`simee-camera`) is the host side of device cameras: a catalog of the host's
cameras and the synthetic sources, one source id scheme for all of them, and a capture hub that
feeds any number of consumers from one capture per source. `emu`'s Android camera HAL service
([below](#android-the-goldfish-camera-hal)) links it, and the API, CLI and MCP tools
([below](#linking-a-device-camera-api-cli-mcp), #323) link a device camera to a source, on
Android and on iOS through the simulator capture shim (#322). The plan is epic #319; the iOS
background is [research/audio-camera.md](research/audio-camera.md) §3.

The camera feed (`feed`, #322; `ios_feed` is its old name) serves one device camera's linked
source over a Unix socket (on Windows an owner-only named pipe, `sim_winpipe::pipe`, the display link's transport: a reader checks who serves it before it sends; a pipe can't be polled for a closed peer or given a write deadline, so a reader that leaves while its source is failing to open is noticed at the next frame write or when the feed stops): BGRA frames with size, frame number and link generation, paced by the
source, one subscription per reader; `Feed::set_source` relinks live. Two readers speak it: the
iOS simulator shim on `<data>/cam.sock` and `<data>/cam-front.sock` (see [ios.md "Camera"](ios.md#camera)), and emu's camera
HAL through a `feed:<socket>` source, which is how an Android device gets another device's screen
([below](#another-devices-screen)). A source that fails (to open, or before its first frame) is
tried again after 0.5 s, doubling to 8 s.

## What exists

| Piece | macOS | Linux | Windows |
|---|---|---|---|
| Host camera listing (`catalog::host_cameras`) | AVFoundation `AVCaptureDeviceDiscoverySession`: built-in, external, Continuity Camera, Desk View, and every CoreMediaIO camera extension | V4L2: every `/dev/video*` node that can capture, with `VIDIOC_QUERYCAP` and the format, size and interval enumerations | Media Foundation: `MFEnumDeviceSources` for video capture devices, each opened briefly for its native media types |
| Virtual camera marking | transport type `virt` (what camera extensions report), or a known name, maker or model (OBS, Camo, mmhmm, "virtual", …) | the v4l2loopback driver or bus (`platform:v4l2loopback-*`), the vivid and akvcam test drivers | a known name, maker or model (OBS, Camo, "virtual", …), or a `root#` / `swd#` device (software-enumerated) |
| Capture from a host camera | `AVCaptureSession` with a BGRA video data output, in the format nearest the request, scaled to each request | V4L2 streaming (4 mmap buffers), YUYV and Motion JPEG to BGRA, NV12 and I420 kept planar ([details](#capture-details)) | an `IMFSourceReader` on the camera's own format, one read at a time on the shared capture loop; NV12, YUY2, I420 and Motion JPEG as on Linux ([details](#capture-details)) |
| Camera permission (`tcc::status`) | `authorizationStatusForMediaType:`, never prompts | none needed (`not-required`) | the camera privacy settings' registry keys (machine and user, "Let desktop apps access your camera", the `LetAppsAccessCamera` policy); `ms-settings:privacy-webcam` opens the page |
| Synthetic sources (`pattern:`, `qr:`, `text:`, `image:`, `solid:`) | all | all | all |
| Video files (`video:`) | `AVAssetReader`, BGRA, upright, looped at the file's own rate ([details](#capture-details)) | MP4/MOV/M4V demuxed in this crate, fragmented or not: Motion JPEG and uncompressed RGB always; H.264, HEVC, VP9 and AV1 in a build with the `openh264`, `hevc`, `vp9` and `av1` features; the same player, upright, looped ([details](#capture-details)) | an `IMFSourceReader` on the file (video processing on, hardware transforms allowed), RGB32 to BGRA, upright, looped at the file's own rate ([details](#capture-details)) |
| Another device's screen (`device:`) | AVDs and simulators | AVDs | the feed serves over an owner-only named pipe (`\\.\pipe\simee-camera-<hash of the device directory>-<name>`); not exercised against a live device yet (below) |
| Hot-plug (`Hub::events`) | `AVCaptureDeviceWasConnected` / `WasDisconnected`, debounced, then a fresh listing diffed against the last | inotify on `/dev` for `video*` nodes, the same way | `CM_Register_Notification` for the camera device interface classes, debounced, then a fresh listing diffed against the last |

Each host camera has a stable id: AVFoundation's `uniqueID` on macOS, the V4L2 bus info on
Linux (`usb-0000:00:14.0-1`, `platform:v4l2loopback-000`) and the device's symbolic link on
Windows (`\\?\usb#vid_046d&pid_085c#…`), with a name, kind (`built_in`,
`external`, `continuity`, `desk_view`, `virtual`, `unknown`), the virtual flag, maker, model,
transport, and its formats (size, pixel format, highest frame rate). Listing never needs the
camera permission.

The listing test prints what the host has and passes with no cameras:

```bash
cargo test -p simee-camera lists_host_cameras -- --nocapture
```

## Source ids

| Id | Source |
|---|---|
| `webcam:<query>` | a host camera: its exact id, its exact name (any case), its index in the listing (`webcam:0`, or `webcam0` as the stock emulator says), or part of its name ignoring case, spaces and punctuation (`webcam:obs` finds "OBS Virtual Camera"). More than one match is an error listing them; none lists what exists. |
| `<name>` | the same as `webcam:<name>` when the id has no `:` |
| `pattern:testcard` | color bars, a marker that moves each frame, and text with the frame number, size, rate and wall-clock time (UTC). A strip of 32 black and white cells across the top carries the frame number for machines: `synth::testcard_seq` reads it back, also from a scaled frame, so a consumer can measure pacing and latency. |
| `qr:<text>` | a QR code of the text (error correction M), black on white with a 4-module quiet zone, as large as fits |
| `text:<text>` | the text in white on dark gray, centered, wrapped at spaces, as large as fits (`\n` breaks lines) |
| `image:<path>` | a PNG or JPEG still, filling the frame (aspect kept, overflow cropped) |
| `solid:<color>` | one color: a name (`red`, `gray`, `orange`, …) or hex (`#336699`, `#369`) |
| `video:<path>` | a movie file's first video track, looped at its own frame rate, upright (the track's rotation applied), filling the frame. macOS: anything AVFoundation decodes (H.264, HEVC, ProRes, Motion JPEG in `.mov`/`.mp4`/`.m4v`). Linux: H.264 (in a build with the `openh264` feature, which the catalog reports `video` as supported by; without it H.264 is refused at open, naming the feature), HEVC, VP9 and AV1 (with the `hevc`, `vp9` and `av1` features, each refused at open without its feature, naming it), Motion JPEG and uncompressed RGB in `.mp4`/`.m4v`/`.mov`, fragmented or not; another codec is refused at open, naming it. Frames up to 8192 px a side and 36 megapixels, as for `image:`. `Unsupported` on other hosts. |
| `device:<udid or name>[:x,y,w,h]` | another simee device's live screen, optionally cropped to a region in that device's pixels: an AVD name, or a simulator's UDID, name or `booted` (macOS). [Below](#another-devices-screen). |
| `feed:<socket>` | a camera feed's socket (absolute path): what emu reads another device's screen from, served by simee. Not for linking by hand: `camera_link` refuses it (link `device:`). |

Everything after the first `:` belongs to the source, so `qr:https://example.com/a:b` works. In a
`device:` id, a last `:x,y,w,h` (four numbers) is the region; any other `:` is part of the name.

### Another device's screen

`device:<A>` makes device A's screen another device's camera feed, so B's app can scan a QR code
or a document that A shows (pairing and login flows, two-device tests). `crates/sim-camera/src/device.rs`.

- **Who captures:** always the simee server (`crates/sim-api-camera/src/device.rs`), never emu.
  `simee-camera` has the id, the crop and the source; the readers that link the Android and iOS
  stacks are in `simee-api`, so `emu` (which links `simee-camera` for its camera HAL) links
  neither, also when `cargo build -p simee -p simee-emu` builds both in one invocation (features
  would unify; there is no feature). `crates/emu-vmm/tests/device_stacks.rs` checks emu's
  dependency graph. Opening a `device:` id anywhere else fails Unsupported, naming the server.
- **To an Android target** (B is an AVD): the server serves A's screen on a feed per camera,
  `cam-<facing>.sock` in B's state directory (`sim_android::camera_feed_socket`; when that path is
  too long for a socket, a hashed name in `/tmp/simee-<uid>`, private (0700, checked ours) and
  named by the user id, not `$USER` or `$TMPDIR`, so the server and a boot agree on it), and
  relinks B's emu to `feed:<socket>` through its console. The link is saved as `device:<A>`
  (`cameras.ini`); a boot hands emu the feed's socket in its place, and the server serves the saved
  links' feeds before emu starts, for `boot` and `boot_many` alike (a boot outside the server hands
  them to it). A server that starts while B already runs (the last one stopped or was upgraded)
  serves the feeds B's emu reads (`camera list` shows `feed:<its socket>`) on its first camera call
  or boot: lazily, so a server that never touches a camera scans nothing. emu shows the test card
  until the feed is served, trying again with the backoff above. Outside a server, `camera_link`
  hands a `device:` link (or the replacement of one) to the running server; with none, it is
  refused on a running B and saved for the boot on a shut-down one. `camera_links` shows the feed
  as the `device:` source it serves, `feed missing` when no server serves it.
- **To an iOS target:** the server's feed for the simulator (the shim's) serves A's screen like any
  source.
- **Frames:** an Android device's through emu's display socket and shared frame ring, asked for
  only what the camera needs: `fps <camera rate>`, and `hello <width>` with the smallest whole
  downscale of A's screen that keeps the region at the camera's resolution
  (`device::needed_width`), asked again when A turns and when a larger or faster camera joins the
  capture (one capture of A serves its largest subscriber, scaled down for each smaller one, never
  the first subscriber's size scaled up). A simulator's through its framebuffer
  `IOSurface`'s frame callback, copied out when the surface's seed says it changed, at most at the
  camera's rate. Each subscriber size is then drawn in one pass: the region cropped, scaled to fill
  the size (aspect kept, overflow cropped from both sides, nearest neighbor), swizzled to BGRA.
- **Pacing follows A:** a capture tick takes the frame A presented since the last tick, waiting up
  to one tick for it, so B gets A's frames as they come up to its own rate; while A's screen is
  still, its last frame repeats at B's rate (shared, not redrawn).
- **Region:** `x,y,w,h` in A's own screen pixels (what `simee screenshot` gives); a region past
  the screen's edge is clamped to it. `camera_link` checks it against A's screen as it is then (A
  running): one off the screen is refused. One that A's screen stops covering later (A turned)
  draws black, said once on stderr, until it is on the screen again: the capture never fails over
  it, so nothing reconnects.
- **Lookup:** an AVD of that name first (the AVD home `emu` and `simee` use), else a simulator by
  UDID, name or `booted`. `camera_link` resolves `booted` first (and saves the simulator's UDID), so
  a self-link can't hide behind it; with no simulator booted it is refused.
- **Errors:** a device's camera linked to its own screen is refused (`camera_link` compares the
  source, as written and as resolved, with the target's UDID or AVD name and its name, ignoring
  case: a feedback loop). A source device that isn't running (no display socket) or isn't booted
  fails the open with `Missing`; one with no AVD and no simulator of that name is `Invalid`; a
  simulator source on Linux is `Unsupported`. No first frame within 5 s is a capture error. A
  source device that shuts down mid-capture (its display socket closes; the simulator leaves the
  booted state) ends the capture with `Missing`, reported as `SourceMissing`; the feed tries it
  again with the backoff. emu shows the test card ("source missing" in its log) whenever its feed
  is up but sends no frame for a second (`feed::STALL`): A not booted yet when B boots, or A shut
  down mid-stream; never black or A's last frame. It stays connected, so A's frames replace the
  card as soon as they come again.

```bash
simee open-url <A> https://example.com/qr                  # iOS; on Android: adb -s <serial> shell am start -a android.intent.action.VIEW -d <url>
simee serve &                                              # captures A and serves the feed
simee camera link <B> --back device:<A>                    # Android: emu relinked to the feed; iOS: the back camera's feed
simee camera link <B> --back device:<A>:0,600,1080,1080    # just the code
```

## Frames and capture

Frames are BGRA, top row first, tightly packed, or planar 4:2:0 (`Pixels::Yuv`: NV12 or I420
with its matrix and range, from an NV12 or I420 webcam), behind an `Arc`: a frame fanned out to
several consumers, and a still repeated every tick, is never copied. A planar frame is fitted to
each subscriber's size as planes (nearest neighbor, each chroma sample from under its block's
top-left pixel), and becomes BGRA only when a consumer calls `CameraFrame::bgra`: once per picture,
shared by every holder. The Android camera HAL repacks a BT.601 limited-range planar frame into the
guest's NV21, NV12, YV12 or YU12 without converting (`sim_core::yuv::from_planes`); its RGB32
preview, the feed (BGRA on the wire) and the desktop's preview convert. A consumer that needs an IOSurface
copies one in with `sim_coresim::videotoolbox::PixelBufferPool::fill`; this crate doesn't link
VideoToolbox.

`Hub` runs one capture per source (keyed by the canonical id, so `webcam:obs` and the camera's own
id share one):

- The first `subscribe` opens the source, and returns its error there: a missing camera, an
  ambiguous name, or the permission.
- The capture runs at the highest frame rate its subscribers asked for. Each subscriber gets
  frames at its own size and rate. A synthetic source draws one frame per distinct subscriber size
  (a QR code keeps its quiet zone and the test card its counter strip at any aspect ratio); a
  camera's frame is fitted to each size. A frame already the right size is shared.
- Sources open outside the hub's lock: a slow `image:` path or camera start delays only subscribers
  to that source.
- `image:` files over 8192 px a side or 36 megapixels are refused before any pixels are allocated.
- A slow subscriber falls at most two frames behind; newer frames are dropped for it, and the
  capture never waits.
- Dropping the last `Subscription` stops the capture at once and drops the source, which releases
  the camera. The next subscription starts a fresh capture.
- A capture that fails (a camera unplugged, frames stopping) ends every subscription with that
  error, after the frames already queued.

### Capture details

**Capture (Linux):** V4L2 streaming. simee picks the format, size and rate nearest the request
(`ENUM_FMT`/`FRAMESIZES`/`FRAMEINTERVALS`) and sets them with `S_FMT`/`G_FMT` and `S_PARM`. It
then streams through 4 mmap buffers (`REQBUFS`, `QBUF`/`DQBUF` with `poll`, `STREAMON`/`OFF`).

- YUYV and MJPEG become BGRA when a subscriber asks for a frame; NV12 and I420 (`YU12`) are
  copied into tight planes and stay planar. YUV is taken as BT.601, limited range (the driver's
  colorspace field isn't read, so an HD camera that sends BT.709 shows slightly off colors).
  Planar rows are read with the stride the driver reports (the Y plane's; I420's chroma rows are
  half of it). Of formats of equal size and rate, NV12 is preferred (it stays
  planar), then I420, YUYV and MJPEG. MJPEG frames that leave out the standard Huffman tables get them added.
- Damaged frames are skipped.
- A camera already in use (EBUSY) gives `Busy`. EACCES gives a permission error naming the `video`
  group. An unplug (ENODEV) gives `Missing`.

**Capture (Windows):** Media Foundation. The camera's native media types are its formats; simee
picks the one nearest the request, size first, then rate (the same choice as V4L2's), selects it on
an `IMFSourceReader` and reads samples on the capture loop's thread. NV12, YUY2 and I420 frames are
handled as on Linux (NV12 and I420 stay planar); Motion JPEG is decoded here. Rows are copied through `IMF2DBuffer2::Lock2DSize` at the pitch it reports, checked against the locked extent (a plain `Lock`
otherwise, unpadded). Types in other formats (RGB, H.264) are ignored. Closing a camera shuts its media source down first, which ends a read
blocked on a stalled camera. An unplug (`MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED`) gives `Missing`,
another program holding the camera (preempted, sharing violation) gives `Busy`, and access denied
gives a permission error.

**Video files (Windows):** `video:` opens the path with `MFCreateSourceReaderFromURL`, selects the
first video stream and asks for RGB32; the reader's video processor converts, with hardware
transforms enabled (a machine whose hardware decoder refuses the reader falls back to software).
The player is the one macOS and Linux use. A frame stays the reader's buffer until a tick shows it,
and is then copied out at the pitch `Lock2DSize` reports (a bottom-up buffer has a negative one),
checked against the locked extent, made opaque and turned by the track's `MF_MT_VIDEO_ROTATION`
(counter-clockwise degrees, so turned back clockwise). A jump or the loop is `SetCurrentPosition`.
What plays is what Windows has codecs for: H.264 in MP4 and MOV, HEVC with the HEVC extension.

**Webcam size and fps (macOS):** the `AVCaptureDevice` format nearest the request becomes
`activeFormat`, matched on size first, then rate.

- Both frame-duration limits are set to the requested rate, or to the nearer end of the format's
  own range.
- The device stays locked across `startRunning`, so the session preset doesn't reset it.
- A device that can't be locked keeps its current format.

**Video files (macOS):** `video:<path>` reads the file's first video track with an `AVAssetReader`
and a BGRA track output (`crates/sim-camera/src/avf.rs`; the timeline is `src/video.rs`).

- Each tick shows the frame the file shows at that moment of playback, so the file plays at its
  own rate whatever rate the capture runs at: a faster capture repeats frames, a slower one skips
  them. Variable frame rates and a first frame after zero keep their timing.
- Only a frame that is shown is copied out of the decoder; frames skipped past are released
  uncopied. A shown frame is fitted once per output size (the player's and the hub's), so a
  repeated frame is the same pixels, not a fresh scale each tick. The hub keeps a fit only while
  a subscriber still asks for its size.
- The file loops: its length is the last frame's time plus the gap before it. At the end a new
  reader starts at the first frame. Once a pass has played, a long stall skips whole passes with
  one reader started at the right time (`timeRange`), without decoding the rest of the pass. A
  stall at least 120 frames behind and past the track's end (its `timeRange`) before the first
  pass has been decoded to it wraps the same way, on the track's end as the length; a smaller
  overshoot decodes on to the end of the pass instead. The first pass decoded to its last frame
  replaces that length with the measured one, so the loop period never depends on whether the
  host stalled. A jump that lands in the gap between the last frame and the track's end (no
  frame there) treats the gap as the end of the pass and starts over, until a pass is measured.
  A one-frame file is a still and is never decoded again.
- A tick decodes at most 120 frames. Further behind than that, playback jumps with a reader
  started one frame before the time due (the track's end is known from its `timeRange`); a
  reader still decodes from the keyframe before it, so a jump costs up to one keyframe interval,
  but hands out frames only from its start time. Playback doesn't jump again until it has reached
  the last jump's time, so a decoder that handed out a jump from its keyframe would catch up over
  a few ticks instead of jumping every tick.
- The track's rotation (`preferredTransform`, in quarter turns) is applied while the shown frame
  is copied out, so a portrait phone recording plays upright, at its turned size. A mirrored
  track's flip is not applied.
- A missing file is an `Io` error and a file with no readable video track `Invalid`, both at
  open, as is a track larger than `image:` allows (`naturalSize`, and each frame again). A decode
  failure mid-file keeps the last frame on show and restarts the reader where playback is, after
  100 ms, doubling; five failures in a row end the capture with the `Capture` error.

**Video files (Linux):** `video:<path>` plays through the same looping player as macOS
(`src/video.rs`: timeline, rate, loop, jumps, retries) with a decoder of this crate's own.
`src/mp4.rs` reads the first video track of an MP4, M4V or MOV file into one table entry per frame
(file offset, size, presentation time, keyframe), from its sample table and, in a fragmented
file, its movie fragments; `src/movie.rs` decodes the frames:

- **Codecs:** uncompressed 24-bit RGB (`raw `) and Motion JPEG (`jpeg`) in every build (the JPEG
  decoder is the one webcams use); H.264 (`avc1`, `avc3`) with `--features openh264`, which builds
  Cisco's OpenH264 decoder from source (`simee`, `emu` and the crates between forward the feature;
  needs a C++ compiler, the [streaming.md](streaming.md#linux-openh264) notes on `nasm` and
  patents apply). Without the feature an H.264 file is refused at open with the flag to build
  with, and the catalog (`camera_sources`) lists `video` as not supported on Linux, with a
  description saying what to build and that Motion JPEG and uncompressed movies still play:
  release builds leave the feature off, so a shipped binary doesn't offer `video:` for the
  files people have (turning it on is a license and size decision). HEVC (`hvc1`, `hev1`; Main
  and Main 10), VP9 (`vp09`; profiles 0 to 3) and AV1 (`av01`) play with the `hevc`, `vp9` and
  `av1` features, each a pure-Rust decoder with no C and no system library, forwarded like
  `openh264` (`cargo build -p simee --features openh264,hevc,vp9,av1`): `rust_h265`, `rusty_vp9`
  and `re_rav1d` (Rerun's fork of the rav1d port of dav1d, the one with a safe Rust API; built
  without its assembly, so no `nasm`). Off by default like `openh264`: each adds to the binary,
  and HEVC carries patent terms of its own. Without its feature a file of that codec is refused
  at open, naming the feature. Pictures deeper than 8 bits are cut to their top 8, and 4:2:2 and
  4:4:4 chroma is sampled down to 4:2:0; monochrome AV1 is refused as it is decoded. ProRes, VP8,
  MPEG-4 Part 2 and interlaced Motion JPEG are refused at open, naming the codec and what plays.
  Decoding is software: there is no VA-API or other GPU path.
- **Containers:** MP4, M4V and MOV. WebM, Matroska and AVI files are refused at open by name
  (their first bytes), saying to remux an H.264 one to MP4 or re-encode it.
- **B-frames:** a stream whose decode order differs from its display order (`ctts` offsets) is
  played in display order. The decoders release pictures in display order, late; each is stamped
  with the earliest presentation time among the frames fed and not yet shown (so a frame the
  decoder drops skews the times after it until the next jump or loop). With OpenH264, which
  drops a picture it can't decode and releases each of a stream with no B-frames as it is fed,
  a stream with no B-frames stamps each picture with the frame just fed, whatever the decoder
  dropped. The others never drop a picture but may hold one back (HEVC's output process does,
  by what the stream signals), so they are stamped by the earliest time waiting. At the end of
  the file the decoder is flushed, and the pictures it still holds are the last frames fed:
  each takes its own frame's time, so the tail of a clip isn't lost.
- **Jumps and loops:** the player asks the decoder to start over at a time. H.264 restarts at the
  keyframe at or before the frame due and decodes forward without copying the frames before it.
  When the frame due is within one tick's decode budget of that keyframe (`DECODES_PER_TICK`,
  120 frames) the first frame handed out is the one showing at that time; further away the first
  frame is the keyframe's and the player decodes the rest over its next ticks (its catch-up,
  120 frames a tick, with no second jump before it gets there), so a jump into a long group of
  pictures never stalls one capture tick. Motion JPEG and raw frames are read by position. HEVC, VP9 and AV1
  restart the same way as H.264.
- **Color:** I420 is converted as BT.709 for pictures at least 1280 wide or 720 high and BT.601
  below, limited range: the stream's own color signaling isn't read.
- **Rotation and mirror:** the track's matrix (`tkhd`), as its nearest quarter turn and whether it
  mirrors (a negative determinant: a mirror of x, then the turn), is applied as the frame is
  copied out, so a front camera's mirrored recording plays as it was shot (macOS applies the
  turn only). A matrix that says nothing means no turn and no mirror.
- **Edit lists:** an `elst` of one segment, or of segments that follow on from each other in the
  media, picks what plays: time 0 is the segment's start (the frame showing then is shown first)
  and frames after its end aren't shown, so a trimmed clip plays and loops only its trim, and an
  encoder's B-frame delay is taken out. H.264 decodes from the keyframe before the segment and
  stops feeding after the last frame it shows. Empty edits before the segment (a delay before
  the video) are dropped: a looping camera has nothing to show then. A list that splices
  segments, holds a frame (rate 0), plays at another rate or leaves a gap after the video starts
  is refused at open, saying which; so is a segment that starts after the last frame. The pass
  lasts as the player measures every file's (the last frame shows for the gap before it), so a
  segment that ends inside a frame loops at that frame's end. Without an edit list the earliest
  frame is time 0.
- **Errors:** as on macOS, a failed frame keeps the last one on show and the reader restarts
  where playback is, five failures in a row ending the capture. A stream whose decoder releases
  no picture in 300 frames in a row (parameter sets it can't read, say) fails at once instead of
  being fed the whole file.
- **Fragmented files:** a header with `mvex` (a live recording's, a stream's, ffmpeg's
  `-movflags frag_keyframe+empty_moov`) plays its frames from every movie fragment after the
  header (`moof`), following the frames the header's own table holds: each track fragment of the
  video track (`traf`, by track ID), its runs (`trun`) with their data offsets, durations, sizes,
  keyframe flags and composition offsets, what a run leaves out taken from the fragment header
  (`tfhd`) or the track's defaults (`trex`), a fragment's decoding time from its `tfdt` or else
  running on from the frames before it. A fragment cut short by the end of the file (a recording
  still being written) is left out with any after it: the frames before it play. Fragment
  headers together are capped at 256 MiB, and the frame cap below counts every fragment's.
  The random-access index (`mfra`) and segment index (`sidx`) aren't needed and aren't read.
- **Not read:** a second video track, audio. A track
  whose boxes don't parse is skipped for the next video track; a time table longer than the
  frame table is cut to it. A file is refused if a frame lies past its end (a truncated
  download), has more than 2 million frames, or a `moov` over 256 MiB. Every table count is
  checked against its box before anything is allocated, and times, offsets and edit lists use
  checked arithmetic: a value that would overflow refuses the file. Tests open mutated files
  (flipped bytes, 32- and 64-bit fields set to extremes, cut short), fragmented or not, and
  every test clip, and read what opens, without a panic.
- Test clips (`crates/sim-camera/fixtures/`, their generation commands in its README):
  `clip-64x48.mp4` is OpenH264's own encoding of eight frames (`cargo test -p simee-camera
  --features openh264 write_the_h264_fixture -- --ignored` writes it again), and
  `clip-x264-64x48.mp4` the same frames from ffmpeg's libx264 with B-frames, so the decoder is
  also checked against a stream it didn't encode. The same frames as HEVC (8-bit with B-frames
  and an edit list, and 10-bit), VP9 and AV1, each 1 to 4 KB, play through their decoders
  (`cargo test -p simee-camera --features hevc,vp9,av1`), and two fragmented files (Motion JPEG
  in MOV, which every build plays, and H.264 with B-frames in MP4) are read whole.

**Hot-plug:** `Hub::events()` gives `Added` and `Removed` events.

- **Linux:** inotify on `/dev` for `video*` nodes.
- **macOS:** `AVCaptureDeviceWasConnected` and `AVCaptureDeviceWasDisconnected`.
- Signals are debounced (300 ms quiet, 2 s cap) before the cameras are listed again and compared
  with the last listing.
- `SourceMissing` is reported when a running capture loses its camera.
- The watch starts with the first stream and stops with the last.

## Linking a device camera (API, CLI, MCP)

Four API methods (docs/api.md), the `simee camera` commands (docs/cli.md) and the same four tools in
the MCP server's `camera` toolset (docs/mcp.md):

| Method | CLI | What it does |
|---|---|---|
| `camera_sources {kind?}` | `simee camera sources [--kind host\|virtual\|synthetic]` | The host's cameras (each with its `virtual` flag) and the synthetic kinds, each with the `source` id to link, and the camera permission's status and fix. Reads the TCC status; never prompts. `ready` says per platform whether a camera can be linked from this process: on iOS, whether the capture shim is built and insertable (`error` names what is missing). |
| `camera_link {device, facing, source}` | `simee camera link <device> [--back\|--front\|--both] <source>` | Links a camera (`facing`: back, front or both) to a source. |
| `camera_unlink {device, facing?}` | `simee camera unlink <device> [--back\|--front]` | Removes the link (default both); the camera goes back to the AVD's own (`hw.camera.*` in config.ini: none, the test card, or a source id there). |
| `camera_links {device?}` | `simee camera links [<device>]` | Every link, one row per camera, with its state. |

`boot` takes `camera_back` and `camera_front` (`simee boot <device> --camera-back <source>
--camera-front <source>`): each is linked as `camera_link` does, then the device boots.

- **Sources:** any source id above, `emulated` (the test card) or `none` (the camera off), or a
  host camera's name, index or part of its name: `obs` finds "OBS Virtual Camera", and a name
  that matches several cameras fails, listing them. A host camera is saved by its stable id
  (`webcam:<id>`), so a rename or a replug keeps the link. An `image:` or `video:` path must be
  absolute and name a file that exists when it is linked (the CLI makes a relative one
  absolute); `video:` links on macOS, Linux and Windows only (a codec the host doesn't decode is refused
  by the emulator when it opens the file, not at the link).
- **Saved:** links live in the device's state (`<avd>/simee/cameras.ini`, `back=<source>` and
  `front=<source>` lines). Every boot passes them to emu as `-camera-back` / `-camera-front`, so
  they come back after a reboot or a server restart, whichever front end boots the device.
- **Live:** a running device is relinked through emu's console (`camera link`), on the guest's
  next frame. The guest's camera provider lists cameras once, when it starts: a camera that was
  off at boot appears after a reboot, and `camera_link` says so (`note`).
- **States** (`camera_links`): `linked` (running, as saved), `saved` (shut down: applies at the next
  boot), `relinked` (changed from the console since: `live` says to what; the next boot restores
  the saved link), `unsaved` (linked from the console only), `off`, `source missing` (the host no
  longer lists the camera, and emu shows the test card until it is back), `feed missing` (a `device:` link whose feed this server no longer serves: link again) and `permission missing`
  (with the fix).
- **Errors name the fix:** a camera permission that isn't granted (the table above; checked
  before a webcam is linked), an ambiguous or unknown name (with the matches, or what exists and
  the synthetic sources), a device the stock emulator runs (boot it with `simee boot`), and an emu
  built before its camera console (#321: rebuild it and reboot).
- **iOS** ([below](#ios-simulators)): the same methods and flags, served by the simee server.

### iOS simulators

A simulator has no camera of its own: simee injects its capture shim (`shims/ios-camera`, see
[ios.md "Camera"](ios.md#camera)) into the device's apps and feeds it from the linked source.

- **One feed per camera** (#691). The back and front cameras link independently, as an AVD's
  do: the back camera's feed is on `<data>/cam.sock`, the front's on `<data>/cam-front.sock`, and
  `--back`, `--front` or both link those cameras alone; `--camera-back` and `--camera-front` on
  `boot` may give different sources. The shim reads the feed of the camera an app has open, so
  an app that switches cameras (a flip button swapping its session's input) reconnects to the
  other camera's feed and shows its source. A camera with no link isn't there: the shim's
  variable for it is `none`, and the app's discovery lists only the other camera. Unlinking one
  camera leaves the other linked; unlinking the last takes the shim out.
- **The server owns the feeds.** A booted simulator's feeds (`feed::Feed`, one per linked camera)
  run inside the simee server (`simee serve`) for as long as it runs, and a relink moves every
  connected app to the new source without a reconnect. A command that runs in
  its own process (`simee camera link` with no server running, or an MCP server) hands the call to
  a running server of the same build, or fails naming `simee serve` and saves nothing. Linking a
  shut-down simulator only saves the link, so it needs no server.
- **The desktop owns a feed it serves.** The desktop window serves the API on
  `$TMPDIR/simee-desktop.sock` (`/tmp/simee-desktop-<hash>.sock` when that path is too long for a
  socket), so a feed linked through it lives in the window. A command outside
  a server hands its call to `simee serve`, else to the desktop. A `simee serve` that finds the
  camera's socket served by another process fails with "the simee desktop serves this device's
  camera: change it there, or quit it"; its `camera unlink` asks the desktop to unlink (stopping
  its feed) or fails with the same words and changes nothing. The desktop and `simee serve` are
  different executables, so they reach each other by a peer handshake (the same build, a server
  on a socket this user owns) rather than the CLI's same-executable one; a forwarded call is
  never forwarded again, and a process never calls the socket it serves on itself. Quitting the
  window stops its feeds and removes their sockets.
- **Injection** is device-wide: `launchctl setenv DYLD_INSERT_LIBRARIES <shim> SIMEE_CAMERA_SOCKET
  <back socket> SIMEE_CAMERA_SOCKET_FRONT <front socket>` (`none` for a camera with no link) in
  the device's launchd, joined with `:` to a library already inserted (the network
  shaper's), and taken out again on unlink. Apps started afterwards get the camera; apps that were
  already running need a relaunch (`simee terminate`, then `simee launch`), and the first link's
  `note` says so. An app still needs its camera permission: `simee privacy <udid> grant camera
  <bundle id>`.
- **The shim** is found at `$SIMEE_CAMERA_SHIM`, else in `ios-camera/` beside the simee
  executable or one directory up (`target/ios-camera/`, where `shims/ios-camera/build.sh` writes
  it for `target/{debug,release}/simee`), with `libsimee-camera-hooks.dylib` beside it. A link
  fails naming the build command when it is missing, and refuses a path with a `:` or a line
  break (dyld would split it). The link copies the shim and its hooks to
  `<data>/simee/camera-<hash>/` in the device's data directory and inserts that copy, so a
  rebuild, `cargo clean` or a removed worktree can't leave the device inserting a missing
  library; an erase removes the copy with the link. Before the `setenv`, a `launchctl` runs with
  the shim inserted, and a dyld failure refuses the link with nothing injected. A `launchctl` that
  prints anything on stderr is an error (never "unset"), and an unlink succeeds only once the
  device's environment no longer holds the shim. A link and an unlink of one device run one at a
  time.
- **The injection outlives the server.** `DYLD_INSERT_LIBRARIES` lives in the device's launchd
  for the rest of that boot. When `simee serve` exits, or the device is shut down outside simee
  (`simctl`, Simulator.app, an in-process shutdown), nothing takes it out: every app launched
  afterwards gets the hooks and a simulated camera with no frames. Clear it with `simee camera
  unlink <udid>` (needs the device booted) or by rebooting the device. A device shut down
  outside simee also keeps its feed thread in the server until the device is linked again.
- **Saved** like Android's, in the simulator's data directory (`<data>/simee/cameras.ini`; an
  erase removes it). A boot through simee (`simee boot`, the `boot` method) reapplies the saved
  links: on a server it starts their feeds and injects the shim; elsewhere it hands the links to a
  running server. A shutdown, erase or delete through simee stops the feeds.
- **States:** `linked` (served as saved), `relinked` (the feed serves something else; `live` says
  what), `shim missing` (a feed serves it, but `network_shape` or `network_clear` replaced the
  device's `DYLD_INSERT_LIBRARIES`: link again), `saved` (shut down; or booted with no feed in this server, after a boot outside simee or a
  server restart, with a `fix`: link again), `off` (`none`), and a webcam's `source missing` (its
  apps get no frames until the camera is back) or `permission missing`. A webcam source is
  captured by the server, so it is the server's camera permission (the table below).

```bash
simee serve &                                   # owns the feeds
shims/ios-camera/build.sh                       # once: target/ios-camera/libsimee-camera.dylib
simee privacy <udid> grant camera <bundle id>
simee camera link <udid> --both qr:hello        # both cameras; relaunch running apps
simee camera link <udid> --front pattern:testcard  # the front camera alone; the back keeps qr:hello
simee boot <udid> --camera-back solid:orange    # saved, then applied at the boot
simee camera unlink <udid>
```

```bash
simee camera sources
simee camera link Pixel --back qr:hello      # Pixel back: qr:hello (linked)
simee camera link Pixel --front obs          # Pixel front: webcam:<id> [OBS Virtual Camera] (linked)
simee camera links
simee camera unlink Pixel --front            # Pixel front: none (unlinked)
simee boot Pixel --camera-back pattern:testcard
```

## Camera permission (TCC)

On macOS camera access is a TCC grant held by the capturing process's *responsible app*: the app
that started the simee server (Terminal, iTerm, an IDE, or a launchd job's bundle), not `simee`
itself. Without it a capture gets no frames or black ones, so a webcam source reads the status
first and fails with an error that names the fix instead:

| Status | Fix in the error |
|---|---|
| `authorized` | none: capture starts |
| `denied` | turn it on in System Settings > Privacy & Security > Camera, or `tccutil reset Camera <bundle id>` to be asked again; restart the simee server |
| `not-determined` | ask once from a logged-in session (`tcc::request_access`, which shows the prompt), allow it, restart the simee server |
| `restricted` | a configuration profile or Screen Time blocks it; lift the restriction |
| `not-required` | Linux: access is the device node's mode (usually the `video` group) |

On Windows the status is read from the privacy settings and never prompts: `denied` when camera
access is off for this machine or user, or for desktop apps (Settings > Privacy & security > Camera,
"Let desktop apps access your camera"); `restricted` when the `LetAppsAccessCamera` policy forces it
off; otherwise `authorized`. `tcc::host_advice` answers `open-settings` for `denied`, and the page
is `tcc::WINDOWS_CAMERA_SETTINGS_URI` (`ms-settings:privacy-webcam`).

Only `tcc::request_access` can show the prompt, and nothing calls it implicitly; the tests read
the status and never prompt. Synthetic sources need no permission. The permission errors are
tested with a fake status (`tcc::Authorizer`).

### Which app holds the grant (#1346)

The fix names the app macOS attributes the process to, read once per process
(`tcc::responsible`: libsystem's `responsibility_get_pid_responsible_for_pid`, the app bundle
around that process's binary, and its signature from `codesign -d`), and `camera_sources` reports
it beside the status as `permission.responsible` (`name`, `bundle_id`, `path`, `is_self`) with an
`action`: what the person can do here. `tcc::advise` is the pure decision:

| Responsible app | Status | Fix and `action` |
|---|---|---|
| hardened runtime without `com.apple.security.device.camera` (Claude Code, an IDE helper, a CI runner's `node`) | `denied` or `not-determined` | macOS never asks it and System Settings never lists it (tccd logs "Prompting policy for hardened runtime"): start simee from simee.app or Terminal. `none` |
| simee.app itself, ad-hoc signed | `denied` | its grant is pinned to the cdhash of the build that was allowed, so a rebuilt simee.app reads as denied while System Settings still shows simee on: `tccutil reset Camera dev.simee.desktop` and ask again. `reset-and-ask` |
| any other app | `denied` | turn that app on in System Settings > Privacy & Security > Camera, or `tccutil reset Camera <its id>`. `open-settings` |
| any, and this process's bundle has `NSCameraUsageDescription` | `not-determined` | allow it in the prompt. `ask` |
| any, without a usage description (`cargo run`, the CLI) | `not-determined` | this process can't show the prompt: open simee.app (`scripts/desktop-app.sh --open`). `none` |

The desktop's Camera pane shows the status with whose it is ("Camera access for simee
(dev.simee.desktop): denied"), the fix, and the one button the `action` names: Allow camera
access, Open Camera settings, or Reset and ask again (which runs the `tccutil reset` and then the
prompt). Only simee.app's bundle carries the usage description (`assets/macos/Info.plist.in`), so
it is the one simee process that can show the prompt.

### simee.app is its own responsible app

When another process starts `simee.app/Contents/MacOS/simee-desktop` directly (an agent such as
Claude Code, an IDE, a script), macOS would hold that parent responsible, and a hardened parent
without the camera entitlement is never asked. So the desktop's first act is to relaunch itself
disclaimed, the way terminals spawn shells (libsystem's private
`responsibility_spawnattrs_setdisclaim`, looked up at runtime; `tcc::respawn_disclaimed`), and exit
with status 0: the child is its own responsible app and gets simee.app's own prompt and grant.
`tcc::disclaim_decision` relaunches only when the executable is in a bundle with
`NSCameraUsageDescription` (never `cargo run`), the responsible process is another one, and
neither `SIMEE_DISCLAIMED` (set on the child, so it can't loop) nor `SIMEE_NO_DISCLAIM=1` (the opt
out) is set. It relaunches for any parent, not only one macOS can't ask, so the grant is always
simee.app's rather than a terminal's or an IDE's. Headless runs (`--snap`, `--tree`, …) never
relaunch, and a failed spawn carries on in the original process. The parent's PID is gone after
the relaunch: stop the desktop by the PID it prints on stderr, or by its window.

### Live check (2026-11-27)

M3 Max, macOS 26.6.2, built-in FaceTime HD Camera, run from Terminal after allowing its prompt.
The listing found the FaceTime HD Camera (built-in) and one virtual camera (Airtime). A
`webcam:0` subscription at 1280×720 and 30 fps through the hub went as follows:

| Measure | Result |
|---|---|
| First frame after subscribing (includes session start) | 0.56 s |
| Frames received | 150, all at 1280×720 |
| Frame rate | 30.4 fps |
| Interval between frames, p50 / p95 | 33.3 ms / 37.2 ms |

The hub stamps a frame's `tick.wall` when it delivers the frame, not when the sensor exposed it,
so this check cannot measure sensor-to-guest latency. That is #327's benchmark.

## Android: the goldfish camera HAL

`emu` serves the goldfish camera protocol on `qemud:camera` (`crates/emu-vmm/src/pipe/camera.rs`),
so an unmodified system image's camera HAL sees the cameras linked to it.

### Linking

| Flag | config.ini | Values |
|---|---|---|
| `-camera-back S` | `hw.camera.back` | `emulated` or `virtualscene` (the test card, `pattern:testcard`), `webcam0`, `webcam1`, ... (the host's cameras by index), `none`, or any source id above (`qr:hello`, `webcam:obs`, ...) |
| `-camera-front S` | `hw.camera.front` | the same |

A flag wins over config.ini; neither means no camera. A bad flag fails the launch; a bad
config.ini value is reported and that camera is off. A webcam id is resolved, and its permission
checked, when the guest opens the camera, not at launch.

A host camera is never opened implicitly from an AVD's config.ini (opening it triggers the macOS
camera permission and the camera light). From config.ini, `emulated`, `virtualscene`,
`videoplayback`, `webcam0`, `webcamN` and any other bare word mean `pattern:testcard`, `none` means
no camera, and `emu` logs one line when it substitutes the test card for a webcam or another
non-test-card value. A host camera needs an explicit choice: a `-camera-back` / `-camera-front`
flag (`-camera-back webcam0`), the console's `camera link`, or a simee source id in the file
(`hw.camera.back=webcam:obs`). Stock semantics are kept for `emulated`, `virtualscene` and `none`.

### Limits

Each camera allows 4 open sessions; opens of a name that matches no camera, or beyond the cap, are
answered `ko` on the spot without a thread. The guest may start only the frame sizes `list`
offered (up to 1280x720) and gets `ko` for others, including in `offset=` frames. One query is in
flight per session: a query sent before the guest has read the previous reply is answered
`ko:busy` without producing a frame, and a guest that keeps doing so has its pipe closed, so host
memory per session is bounded by one frame. A source that fails to open or dies mid-stream shows
the test card ("source missing" in the log) and is retried every 0.5 s, doubling to 8 s, instead
of freezing on its last frame. A frame whose size doesn't match is `ko:conversion failed`, never
zeros.

The console relinks while the guest runs, and while it has the camera open:

```bash
adb -s emulator-5554 emu camera list                 # back: pattern:testcard / front: none
adb -s emulator-5554 emu camera link back qr:hello   # shows on the guest's next frame
adb -s emulator-5554 emu camera link front none
```

A relink keeps the size the guest opened the camera at: the new source is drawn (a synthetic one)
or fitted (a camera) to it. Unlinking an open camera keeps its last frame until the guest closes
it. The guest's provider reads `list` once, when it starts, so a camera linked after boot that
wasn't linked at boot appears only after the provider restarts (a reboot); one linked at boot can
be relinked freely.

### Protocol

Queries are NUL-terminated; replies are an 8-hex-digit length and a payload: `ok\0`,
`ok:<data>`, or `ko:<reason>\0`.

| Pipe | Query | Reply |
|---|---|---|
| `qemud:camera` | `list` | one line per linked camera: `name=simee-back channel=0 pix=<NV21> dir=back framedims=1280x720,640x480,352x288,320x240,176x144` (back first); `ok\0` when none |
| `qemud:camera:name=<name>` | `connect`, `disconnect`, `stop` | `ok` |
| | `start dim=WxH pix=<fourcc>` (API 30–33) or `start` (API 34+) | `ok`; NV21, NV12, YV12, YU12 (I420) and RGB32 are accepted |
| | `frame video=<n> preview=<n> whiteb=.. expcomp=.. time=..` (API 30–33) | `ok:` then the frame in the started format, then an RGB32 preview, each when its size is non-zero (and must match the started size) |
| | `frame dim=WxH pix=<fourcc> offset=<n> ...` (both HALs; the only one API 34+ sends) | the frame is written into the guest's gralloc buffer at `offset` in the goldfish address-space area; `ok` |

Pixel formats are V4L2 fourccs as decimals. RGB32 is R, G, B, A bytes, as the HAL reads it into
RGBA_8888 buffers; YUV is BT.601 limited range with 2x2-averaged chroma, as stock's converters
make it (`sim_core::yuv`). `whiteb` and `expcomp` are ignored (sources are drawn as they are), and
no frame timestamp is returned, so the HAL stamps frames with its own clock. Each session answers
from a thread of its own, so a source's first frame (up to 500 ms) or a conversion never stalls
the pipe transport that also carries adb. `EMU_CAMERA_LOG=1` logs every query; without it emu logs
the session queries and the first three frames after each start.

The offset path needs the address-space device, which emu has with graphics; without it (`-gpu
off`, the software device path) offset frames answer `ko`, so API 34+ guests get no camera frames
there.

Orientation isn't part of `list`: the guest HAL fixes it (the API 34+ provider reports 90° for the
back camera and 270° for the front, which it also mirrors), so a portrait app shows a landscape
source turned, as stock does with `webcam0`.

### System images

From the images' vendor partitions (`strings` on `vendor.img`) and boots under emu:

| API | Camera HAL | Frame path | Properties it reads |
|---|---|---|---|
| 30 | libhardware `camera.ranchu` (EmulatedQemuCamera3) | `video=`/`preview=`, or `offset=` | `ro.kernel.qemu.camera_protocol_ver`, `ro.kernel.qemu.camera_hq_edge_processing`, `ro.kernel.qemu.legacy_fake_camera`, `qemu.sf.fake_camera`, `qemu.camera.webcam.orientation`, `qemu.camera.fake.orientation` |
| 31–33 | the same | the same | as API 30 with `ro.boot.qemu.*` for `ro.kernel.qemu.*`, and `vendor.qemu.sf.fake_camera` |
| 34–36 (and 37) | AIDL `android.hardware.camera.provider.ranchu` | `offset=` only, RGB32 buffers (it converts to YUV and JPEG itself) | `ro.boot.qemu.camera_hq_edge_processing`, `ro.boot.qemu.legacy_fake_camera`, `vendor.qemu.sf.fake_camera` |

None of the properties is needed for the qemud cameras. emu sets only `camera_hq_edge_processing=0`,
as stock does unless it runs with `-camera-hq-edge`. The provider waits a
moment for `vendor.qemu.sf.fake_camera` and goes on, and `qemu.sf.fake_camera` unset means none
of the HAL's own fake cameras, so every camera is one of simee's.

Verified on an API 36 google_apis AVD booted by emu (`-camera-back emulated -camera-front
solid:orange`): the stock Camera app (`am start -a android.media.action.STILL_IMAGE_CAMERA`) shows
the test card with its counter advancing at 30 fps (frame 178 to 755 in 19 s), `camera link back
qr:hello` shows the QR code within a second, and the front camera shows its own source throughout.
On an API 33 google_apis AVD the libhardware HAL starts the back camera with `start dim=1280x720
pix=<YU12>` and reads `frame video=1382400 preview=0 ... time=1`: the same app shows the test card
and the relink to `qr:hello`.

## Not yet

Windows (#2023): the Media Foundation capture, hot-plug and privacy status are in `sim-camera` and
build and lint for Windows in CI, but have not been run against a real camera: the format choice,
the frame layout and the privacy mapping are unit-tested on every host, the COM calls are not.
`video:` files on Windows (Media Foundation's source reader) are unit-tested for their frame layout,
rotation and timing but haven't played a real file: the reader's rotation handling, hardware
decode and seek accuracy are unchecked. The feed to a device waits for #250's transport.

Left of #335, each in an issue of its own:

- `video:` on Linux plays H.264, HEVC, VP9 and AV1 only in a build with their features (release
  builds leave them off), Motion JPEG and uncompressed movies always, in MP4, M4V and MOV,
  fragmented or not, decoded in software; other codecs (ProRes, VP8), WebM, Matroska and AVI,
  and edit lists that splice or change the rate are refused by name ([above](#capture-details),
  #682). macOS doesn't apply a mirrored track's flip. A `video:` link hasn't been run on a device yet (a guest's
  camera app showing the file, Android and iOS). Linux decode cost isn't measured under the
  quiet-host protocol (docs/benchmarks.md "Not yet measured").
- A live capture from a macOS camera has no automated test: it needs the camera permission, which
  the tests never ask for. The nearest-format selection was checked live once ([Live
  check](#live-check-2026-11-27), 1280x720 at 30 fps); the live check of hot-plug, and confirming
  that the device notifications arrive without a main run loop, are still to do (#681). Linux
  capture has only run against a fake V4L2 device (#683).
- IOSurface-backed frames (macOS): every macOS frame is BGRA bytes (#679). Planar frames (#680)
  come only from Linux NV12 and I420 webcams, which are preferred over YUYV at equal size and rate; YUYV webcams, Linux H.264 `video:` files (I420 from
  the decoder, turned upright as BGRA) and macOS cameras are still converted to BGRA at capture.
  The CPU an NV12 webcam linked to an Android camera saves has only a host measurement against a
  synthetic webcam (`scripts/bench/camera.sh`'s `hal` arms), not one on a real webcam and device.
- `device:`: the optional `:warp` (a mild perspective and noise, like a camera pointed at a phone)
  isn't done. Not yet run on devices: the checks (a QR code on A, B's back camera linked to
  `device:<A>`, B's scanner fixture decodes it, Android to Android and iOS to iOS) are to do.

Camera links (#323):

- iOS: `help` and docs/api.md still list `camera_link`, `camera_unlink` and `camera_links` as
  Android methods (the method table changes after #266). A server doesn't serve the feeds of
  simulators booted before it started (or booted outside simee) until they are linked again;
  `boot_many` doesn't reapply saved links. Two sessions running at once on different cameras (multi-camera capture) both get the
  camera started or reconfigured last: the shim reads one feed at a time.
- `fps` and `size` on `camera_link`: an Android guest picks its camera's size itself (from the
  sizes `list` offers) and its rate, so they are not taken yet.
- The source list as an MCP resource: the `camera_sources` tool only.
- `source missing` comes from the host's camera listing (a webcam link whose camera isn't listed
  now); emu's own capture failures are in its log (`<avd>/simee/emu.log`).

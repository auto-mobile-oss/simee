# Streaming

Device video over WebRTC: simee publishes each device's screen as H.264 over WHIP to a media
server (MediaMTX), and browsers play it over WHEP. The plan is epic #262; this page describes what
exists and what comes next.

## `sim-rtc`: the WHIP publisher

`crates/sim-rtc` (published as `simee-rtc`) takes an H.264 elementary stream (Annex B access
units with presentation times) and publishes it to a WHIP endpoint. It has no async runtime: the
WHIP requests block the caller, and the media path is one thread per publisher that sleeps on its
UDP socket.

```rust
let config = PublisherConfig::new("http://127.0.0.1:8889/device-1/whip");
let mut publisher = Publisher::connect(config, |event| match event {
    PublisherEvent::KeyframeRequested(_) => { /* encode an IDR next */ }
    PublisherEvent::BitrateEstimate { bps, .. } => { /* retarget the encoder */ }
    _ => {}
})?;
publisher.send(&access_unit, pts)?; // Annex B, one picture
// drop(publisher) or publisher.close(): DELETE the WHIP resource
```

| Module | What it does |
| --- | --- |
| `whip` | RFC 9725: POST the SDP offer (`application/sdp`), `201 Created` with `Location` (resolved against the endpoint) and `ETag`, up to 3 redirects, PATCH trickle ICE (`application/trickle-ice-sdpfrag`, `If-Match`; `405`/`501` means the server doesn't trickle), DELETE to end (`404` counts as done), `Authorization: Bearer` |
| `http`, `url` | A blocking HTTP/1.1 client on `std::net`: one deadline for the whole exchange, `Content-Length`, chunked and read-to-close bodies, size limits, no header injection |
| `h264` | Annex B splitting, access units, the SPS `profile-level-id`, the check that a stream may go out on the negotiated one, and the cached SPS/PPS put in front of every IDR |
| `rtp` | RFC 6184 packetization mode 1: single NAL unit packets and FU-A fragments at the MTU (1200 by default), the marker on each access unit's last packet, 90 kHz timestamps from the PTS; a depacketizer (also STAP-A) for tests and receivers |
| `sdp` | The `profile-level-id` the answer settled on; trickle ICE fragments |
| `publisher` | `Publisher`: str0m in RTP mode with one send-only H.264 format, one host candidate, the media thread, the keyframe-request throttle and the encoder callback |
| `datachannel` | The `simee-input` data channel protocol: viewer input decoded and validated, rate limited, moves coalesced, handed to an `InputSink`; acks that echo the viewer's timestamp (see "Input over a data channel") |

Rules it enforces:

- **Plaintext WHIP only to loopback.** `http://` to any other host is refused unless
  `allow_plaintext` is set (a trusted LAN): the DTLS fingerprints that authenticate the media would
  cross the network in the clear, so whoever is on the way could take the stream. The bearer token
  is never sent that way: with a token the URL is refused, `allow_plaintext` or not. The `Location`
  and redirects are held to the same rules.
- **`https` is always checked.** The certificate must come from a public authority (Mozilla's roots, over
  rustls) and name the host, and nothing turns the check off. The authority isn't configurable, so a
  server with a private one's certificate is refused. It needs the `tls` feature, which `simee` and the desktop have on.
- **The SPS must match what was negotiated.** The offer carries the configured
  `profile-level-id` (Constrained Baseline `42e01f` by default; Main `4d001f` and any other value
  work); the answer's is the session's. Every SPS sent must have the same `profile_idc` and a level
  no higher, or `send` refuses the access unit (`Error::ProfileMismatch`). A Baseline session
  takes Baseline with or without `constraint_set1`, as AutoMobile learned from Android encoders
  that emit `42 80 xx`.
- **Every IDR goes with its SPS and PPS**, from the access unit or the last ones seen, so a viewer
  that joins late or recovers from loss can decode it. Access units before the first IDR are
  dropped (`Sent::WaitingForKeyframe`); an IDR before any SPS/PPS is refused.
- **Keyframe requests reach the encoder, throttled.** PLI and FIR become
  `PublisherEvent::KeyframeRequested`, at most one per `keyframe_interval` (500 ms); requests
  inside it are coalesced into one at its end, never dropped.
- **Bandwidth estimates reach the encoder.** TWCC estimation (str0m's, on by default from 1 Mbit/s,
  probing up to `max_bitrate_bps`) and REMB from the server become
  `PublisherEvent::BitrateEstimate`. NACKs are answered from str0m's RTX cache.
- **The resource is deleted** when the publisher is dropped or closed, and when `connect` fails
  after the POST.

### Why str0m

[str0m](https://github.com/algesten/str0m) is sans-IO WebRTC: ICE, DTLS-SRTP, RTP/RTCP, NACK/RTX,
TWCC and the pacer as a state machine that the caller feeds with datagrams and time. That fits
simee, which has no async runtime (the MCP server avoided tokio for the same reason,
[benchmarks.md](benchmarks.md#mcp-server)). webrtc-rs needs tokio. Dependency trees, from a
scratch package each (`cargo tree -e normal --prefix none | sort -u | wc -l`, 2026-11-27):

| Stack | Crates in the normal tree |
| --- | --- |
| `simee-rtc` on str0m 0.26, macOS (CryptoKit backend) | 70 (80 with build dependencies) |
| `simee-rtc` on str0m 0.26, Linux, default features | 52 |
| `simee-rtc` on str0m 0.26, Linux, `--features rust-crypto` | 109 |
| `webrtc` 0.21 (webrtc-rs), default features | 219, tokio among them |

The publisher uses str0m's RTP mode and packetizes itself, so the MTU, the marker bit and the
SPS/PPS-before-IDR rule are ours and tested here; str0m does SRTP, the RTX cache and the pacer.
The counts include the root package.

### DTLS backends

str0m needs a crypto backend for DTLS. sim-rtc uses CryptoKit (`str0m-apple-crypto`) on Apple
targets, which builds no C. Elsewhere it uses str0m's RustCrypto backend, in every build: behind a feature, it was missing from the
release builds, which couldn't stream (#3657). It still generates its certificate with `rcgen`, which builds aws-lc's C, so
the cross-lints from a host with no C compiler for the target (`--cfg simee_no_cross_c`) leave it out. There
`Publisher::connect` is `Error::Unsupported` and the publisher's end-to-end tests print SKIP; everything else (WHIP, HTTP, H.264, RTP) builds and tests everywhere.

### Tests

`cargo test -p simee-rtc`. The end-to-end tests (`tests/publish.rs`) run a fake WHIP server on
`std::net` whose answer comes from a str0m receiver on loopback UDP: offer and answer, ICE and
DTLS, every access unit back intact (FU-A included) with SPS/PPS before each IDR, PLI to the
callback, a bandwidth estimate, DELETE on drop, and refusals (profile mismatch, IDR without
parameter sets, a rejected answer). The fixtures are ten 96x64 frames of ffmpeg's `testsrc`
encoded by libx264 (Constrained Baseline `42c01e` and Main `4d401f`, two GOPs, about 3 KB each):

```bash
ffmpeg -f lavfi -i testsrc=size=96x64:rate=10 -frames:v 10 -c:v libx264 -profile:v baseline \
  -level 3.0 -g 5 -keyint_min 5 -sc_threshold 0 -bf 0 -pix_fmt yuv420p -x264-params slices=1 \
  -f h264 testsrc-baseline.h264   # -profile:v main -level 3.1 for testsrc-main.h264
```

`publishes_to_a_local_mediamtx` (ignored) publishes the fixture to a running MediaMTX
(`SIMEE_WHIP_URL`, default `http://127.0.0.1:8889/simee-test/whip`).

### The MediaMTX harness (#267)

`tests/mediamtx/mediamtx.yml` is the test config: WHIP and WHEP on loopback, the control API on,
`webrtcTrackGatherTimeout: 30s` (AutoMobile measured first frames up to 15 s on a device; the 2 s
default closes the publisher first), host candidates only (no STUN), RTSP, RTMP, HLS, SRT, MoQ,
metrics and pprof off, and anonymous publish, read and API from loopback only. It is valid on its
own (ports 8889, 9997 and 8189); the harness and the script start it on free ports through
MediaMTX's `MTX_*` environment overrides instead.

- **Finding MediaMTX.** `$MEDIAMTX_BIN`, else `mediamtx` on PATH. Nothing is downloaded by the
  tests or `scripts/mediamtx.sh` (`scripts/mediamtx-fetch.sh` fetches the pinned release, "In CI"
  below); with no binary the MediaMTX tests print `SKIP: no MediaMTX ...` and pass, unless
  `SIMEE_REQUIRE_MEDIAMTX` is set.
- **Rust.** `crates/sim-rtc/tests/common/mediamtx.rs` (which `common/mod.rs` re-exports, and `simee-whep-tests` includes by path) has `MediaMtx`: it writes the config to a temp dir,
  starts the server on free ports, waits for `GET /v3/config/global/get` (failing with the log when
  the process dies or stalls), exposes `api_get` and `ready_path`, and on drop kills the child by
  the PID it spawned, removes the temp dir and, if the test is panicking, prints the server log.
  `tests/mediamtx.rs` publishes both fixtures (Constrained Baseline and Main) with the publisher
  and checks through the API that the path is `ready` with an `H264` track of the fixture's profile.
- **By hand.** `scripts/mediamtx.sh start` prints `WHIP_URL`, `WHEP_URL`, `API_URL`, the PID and
  the log path; `stop` kills the recorded PID; `status` reports it. `MEDIAMTX_STATE` moves its
  state dir. Like the Rust tests, the script exits 3 with a message when there is no binary.

Run it: `MEDIAMTX_BIN=/path/to/mediamtx cargo test -p simee-rtc --test mediamtx`.

#### In CI

CI's `mediamtx` job (`.github/workflows/post-merge-mediamtx.yml`, after each merge to main; and the macOS `lint-test` job for the same MediaMTX tests) runs all of `simee-rtc`'s tests
against MediaMTX v1.19.2, so the publisher's end-to-end tests (WHIP to
the fake server, the input channel, MediaMTX) run on Linux; the `linux` job has no MediaMTX, so the tests
that need it skip there. `scripts/mediamtx-fetch.sh` is the one place with the pin: the version
and the SHA-256 of each release archive, taken from the release's `checksums.sha256`.

| Archive | SHA-256 |
| --- | --- |
| `mediamtx_v1.19.2_linux_amd64.tar.gz` | `f9c601cc303ceca8fad2883917b022882672c5bc56311e92dbceb16e5f20c60c` |
| `mediamtx_v1.19.2_linux_arm64.tar.gz` | `562f419912a8668c18216a9e8c95359ec82fbb754e4a44e2953ef62b98eec688` |
| `mediamtx_v1.19.2_darwin_arm64.tar.gz` | `c225e46ab65295f95ee9fcda75703129c07add8852483abda09299a78524391f` |
| `mediamtx_v1.19.2_darwin_amd64.tar.gz` | `b8851bf53d1e0d6d078240d54e78517a3a239b40040b22cddddf5a0ef2712c17` |

The script checks the archive against its pin on every run and unpacks the binary only from a
verified archive; a mismatch deletes it and fails. By hand: `export
MEDIAMTX_BIN=$(scripts/mediamtx-fetch.sh)` (cached under `~/.cache/simee`). To bump MediaMTX,
change the version and the four hashes there, nothing else. The job sets `SIMEE_REQUIRE_MEDIAMTX`,
which turns a skipped MediaMTX test (no binary, no DTLS backend) into a failure, so a broken
download can't go green; a `MEDIAMTX_BIN` that names no file always fails.

The `mediamtx` job also runs the Chromium playback tests, with the pinned Chrome for Testing from `scripts/chrome-fetch.sh`, and macOS's `lint-test` job runs them in a step of their own ("Chromium playback tests" below). Both run only when `scripts/ci-scope.py`'s `streaming` output is true, and on main.

The archive is not cached with `actions/cache`: the download, check and unpack take about 1.4 s,
a cache restore costs about that, and the repository's Actions cache is full. The job's build
is cached by `rust-cache` like the others, saved from `main`.
The macOS `lint-test` job fetches the darwin arm64 pin the same way and runs the same MediaMTX tests (simee-rtc is one of the crates it tests; on a pull request, when the change can reach it), with `SIMEE_REQUIRE_MEDIAMTX` set; no extra macOS job. The `mediamtx` job's Rust build restores the `linux` job's cache and saves none of its own (the Actions cache is over its limit).

What the first real run (v1.19.2, Linux amd64) settled:

- The harness's guesses held: the `MTX_WEBRTCADDRESS`, `MTX_APIADDRESS`,
  `MTX_WEBRTCLOCALUDPADDRESS` and `MTX_WEBRTCLOCALTCPADDRESS` overrides move the listeners (the
  log says so), `GET /v3/config/global/get` answers when the API is up, an unknown path is `404`
  with `{"status":"error","error":"path not found"}`, and a published path reads
  `{"name":...,"ready":true,"source":{"type":"webRTCSession",...},"tracks":["H264"],"tracks2":[{"codec":"H264",
  "codecProps":{"width":96,"height":64,"profile":"Main","level":"3.1"}}],"inboundBytes":1684,...}`.
- The test now asserts more of that: a WebRTC source, a single H264 track, MediaMTX's own reading
  of the SPS profile (`Baseline` for the Constrained Baseline fixture, `Main` for the Main one: the
  profiles `Publisher` negotiated reach the server intact) and bytes received.
- The start waits for the WebRTC listener as well as the API, and retries on new ports when one
  was taken between choosing it and MediaMTX binding it.
- 30 runs of the MediaMTX tests, four at a time, passed with no process or temp dir left behind.

### Input over a data channel (#271)

`Publisher::connect_with_input(config, InputSession::new(sink, InputConfig::default()), on_event)`
adds a reliable, ordered data channel labeled `simee-input` to the offer (an `m=application`
section beside the video); a peer that opens a channel with that label itself is accepted too.
Plain `connect` offers no channel. The channel's messages go to an `InputSession` on the
publisher's thread, which hands validated events to an `InputSink` (`fn input(&mut self, &InputEvent)
-> Result<(), String>`, also implemented for closures) and writes its replies back. Keep the sink
short: it runs where the media is sent. `stream_start {input: true}` wires one to a simee device
("Streams from the API" below).

The channel only reaches a viewer whose peer connection ends at the publisher. MediaMTX doesn't
relay it, and doesn't ignore it either: v1.19.2 refuses an offer with an `m=application` section
(`406`, `{"status":"error","error":"unsupported media 'application'"}`). So `connect_with_input`
fails against a MediaMTX endpoint, and `Publisher::connect_with_input_or_without` (what
`stream_start {input: true}` uses) answers that refusal, and only that one (a 406 to the POST whose
body names `application`), by offering the stream again without the channel, once; it returns why
the channel was dropped. Any other error, including the retry's own, is returned as it is
(`mediamtx_takes_the_stream_without_the_input_channel` runs this against MediaMTX; the
`input_fallback` tests pin the retry rules). Input for a MediaMTX viewer needs a direct peer
connection or a relay of its own, which isn't built: the stream there runs with `input: false`.

**Messages** are one compact JSON object per text frame. Every message has `"v":1` (the version)
and a `kind`; `seq` (an integer) and `t` (the viewer's time in milliseconds, any clock, e.g.
`performance.now()`) are optional and echoed back. Unknown fields are ignored, so a minor
addition stays readable by this version.

| `kind` | Fields | Notes |
| --- | --- | --- |
| `touch` | `phase` (`down`, `move`, `up`, `cancel`), `id` (pointer id), `x`, `y`, `w`, `h` | Multi-touch by `id` (up to 10 down). `x`/`y` in `0..=1` of the frame, `w`/`h` the frame size the viewer saw; `up`/`cancel` may omit the point and lift where the pointer last was |
| `key` | `phase` (`down`, `up`), `usage` or `key` | `usage`: a USB HID keyboard-page usage (`0x04..=0xe7`). `key`: a browser name, a `KeyboardEvent.code` (`KeyA`, `Digit1`, `ArrowLeft`, `ShiftLeft`, `F5`) or a layout-free `KeyboardEvent.key` (`Enter`, `Escape`, `Backspace`, `Tab`, `" "`, `Shift`); turned into the usage |
| `text` | `text` | Typed as it is (an IME commit, a paste) |
| `button` | `button` (`home`, `power`, `volume_up`, `volume_down`, `back`, `app_switch`, `menu`, `assistant`), `phase` (`down`, `up`, `press`; default `press`) | The sink refuses buttons its device lacks |
| `rotate` | `orientation` (`portrait`, `landscape_left`, `landscape_right`, `portrait_upside_down`) | |
| `fold` | `posture` (`closed`, `half_open`, `open`, `flipped`, `tent`) | The Android emulator's postures |
| `wheel` | `x`, `y`, `w`, `h`, `dx`, `dy` | Deltas in pixels of the frame the viewer saw (a `WheelEvent` in pixel mode), positive right and down |
| `ping` | | Answered with `pong` at once |

```json
{"v":1,"seq":7,"t":5123.4,"kind":"touch","phase":"down","id":0,"x":0.5,"y":0.25,"w":590,"h":1280}
```

**Replies**, the same shape:

| `kind` | Fields | When |
| --- | --- | --- |
| `hello` | `protocol` (`simee-input`), `versions` (`[1]`) | Once, when the channel opens |
| `ack` | `seq`, `t`, `rx`, `done` | An input message that carried `t`, once the sink took it: `rx` is its arrival and `done` the sink's return, Unix milliseconds on the server's clock |
| `pong` | `seq`, `t`, `rx` | Every `ping` |
| `error` | `seq` (when readable), `code`, `message` | A refused message; the session carries on |

Error codes: `encoding` (a binary frame or not UTF-8), `json`, `size` (over 4096 bytes), `version`
(no `v`, or not 1), `kind`, `field` (missing, wrong type or out of range: a coordinate outside
`0..=1`, a frame side of 0 or over 16384, a usage outside the keyboard page), `pointer` (a move or
lift for a pointer that isn't down, a second down, an eleventh pointer), `rate`, `sink` (the sink's
own refusal: a button the device lacks, a stale frame). Nothing a viewer sends panics the session:
the JSON reader is the crate's own (sim-rtc has no serde), bounded in depth and size.

**Rate limits and coalescing.** Messages pass a token bucket (1000 per second, bursts of 200);
beyond it they are dropped with one `rate` error per second (carrying the dropped message's `seq`).
An `up`/`cancel` for a pointer that is down, and a key or button `up` for one that is held, are
never dropped, whatever the budget. At most one move per pointer per
`min_move_interval` (8 ms) reaches the sink; moves inside it are replaced by the latest, which is
delivered when the interval ends or before any other event, so order is kept: a lift always
follows the last position. A move replaced before delivery is not acked; the one that replaced it
is. The pointer is freed on `up`/`cancel` even when the sink refuses it, so a finger never sticks. When the channel closes, is replaced by a new one, or the publisher
stops (or the session is dropped), `InputSession::release_all` sends `cancel` for every pointer
still down and `up` for every held key and button, so a viewer that vanishes mid-gesture leaves
nothing stuck. `text` reaches the sink raw: a sink must never pass it to a shell.

**Coordinates.** A point is normalized to the stream frame and carries the size the viewer saw, so
the encoder's downscale (the longest side capped, e.g. at 1280: an iPhone's 1179x2556 is streamed
as 590x1280) and the size the page shows the video at don't matter. `DisplayMap::new(w, h)` (the
device's screen size, upright) maps it: `to_device(&point)` is the device pixel, clamped inside the
display, and refuses a point from a frame of another shape (`StaleFrame`: the device rotated while
the input was in flight) rather than stretching it, allowing the encoder's rounding (even sides,
16-pixel minimum: 4000x20 streams as 100x16). A square display looks the same rotated, so its
rotation can't be detected from the frame's shape; `delta_to_device` scales wheel deltas;
`stream_size(Some(1280))` predicts the encoder's frame (the rule of `simee-encode`'s
`output_size`).

**Latency.** `t` echoed with `rx` and `done` gives the viewer the channel's round trip (`pong`) and
when its input reached the device's input path (`ack`), on the server's clock. Input-to-photon is
that plus the time to the first frame showing the change, which needs the video side: #268 and
#270.

**Tests.** `src/datachannel.rs` unit tests: every kind round-trips through JSON, browser-written
JSON decodes (named keys, surrogate pairs, exponents), every refusal has its code and `seq`, the
mapping through the downscale and the stale-frame refusal, coalescing per pointer with order kept,
acks and pongs, the rate limit, and a refused lift still freeing its pointer. `tests/datachannel.rs`
runs the publisher (the offerer) against a str0m answerer behind the fake WHIP server over loopback
UDP: the answerer sees the channel open and the `hello`, sends a script of touches, keys, text,
buttons, rotation, fold and wheel plus refused messages and a `ping`, and the fake sink gets the
events in order (moves coalesced) while each `t` comes back in an `ack` or the `pong` (a few
milliseconds round trip on loopback), with video flowing beside the channel. A plain `connect`
offers no channel. The Chromium test (a real browser tapping a button through the channel and
seeing the result in the video, with input-to-photon measured) belongs with #268.

## `sim-encode`: the encoder

`crates/sim-encode` (published as `simee-encode`) turns a device's frames into what the publisher
sends: Annex B access units with presentation times, an IDR with its SPS and PPS in front
whenever one is due or asked for. On macOS the encoder is VideoToolbox; on Linux it is OpenH264
([below](#linux-openh264)). It is safe Rust apart from the FFI: `sim-coresim`'s `videotoolbox.rs`
(behind that crate's `videotoolbox` feature, so the CLI doesn't load VideoToolbox) and one
`SetOption` call in `src/openh264.rs` (the runtime bitrate change OpenH264's Rust crate lacks).

```rust
let context = Context::new()?;
let mut source = IosSource::new(context.device(udid)?)?; // or AndroidSource::connect(avd_dir, 0)?
let mut encoder = VtEncoder::new(EncoderConfig { fps: 30, max_size: Some(1280), ..Default::default() })?;
let controls = Arc::new(Controls::default()); // request_keyframe(), set_bitrate(), stop() from any thread
stream::run(&mut source, &mut encoder, Pacing::new(30, Some(Duration::from_millis(500))), &controls, |unit| {
    publisher.send(&unit.data, unit.pts)?; // simee-rtc
    Ok(Flow::Continue)
})?;
```

`examples/publish_device.rs` does exactly that against a WHIP URL, wiring the publisher's
`KeyframeRequested` to `Controls::request_keyframe` and `BitrateEstimate` to
`Controls::set_bitrate`, and offering the first IDR's own `profile-level-id` (VideoToolbox picks
the level from the frame size: a full-size iPhone frame is level 5.x, which the default `42e01f`
offer would refuse).

**The encoder.** A `VTCompressionSession` with the hardware encoder required, preferred (the
default; `VtEncoder::hardware()` says whether it fell back to software) or avoided; Constrained
Baseline (`kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel`, looked up at run time: macOS 12)
or Main; `RealTime`, no frame reordering, `MaxKeyFrameInterval` and `MaxKeyFrameIntervalDuration`
from `keyframe_interval` (2 s), `AverageBitRate` (4 Mbit/s) and a `DataRateLimits` ceiling over
one second (8 Mbit/s), `ExpectedFrameRate`. An IDR on demand is
`kVTEncodeFrameOptionKey_ForceKeyFrame`. Each picture is submitted and then completed
(`VTCompressionSessionCompleteFrames` up to its timestamp), so one picture is in flight at a time
and the latency below is the whole of it. VideoToolbox keeps the SPS and PPS in the format
description and stores NAL units behind 4-byte lengths; each keyframe's parameter sets are cached
and every IDR goes out as `SPS PPS [SEI] IDR` with start codes. A new input size (a rotation)
makes a new session, which starts with an IDR.

**Inputs, with no color conversion on the CPU.** iOS: the framebuffer `IOSurface` itself,
wrapped as a `CVPixelBuffer` (`CVPixelBufferCreateWithIOSurface`, rewrapped only when the surface
changes); VideoToolbox converts BGRA to YUV on the GPU/media engine. The picture is upright, as
`screenshot`'s is (#3055): where the interface is turned (a device in landscape, an iPhone Duo's inner
screen in portrait), a `VTPixelRotationSession` (macOS 13; a copy on the CPU before) first turns the
surface into a buffer of its own, and a turn starts a new session with an IDR, as a new size does. Android: emu's frames come
through the shared ring (`shm`), a reader thread keeps only the newest, and the encoder takes it
with one copy into an IOSurface-backed `CVPixelBufferPool`. CoreVideo allocates no IOSurface
`RGBA` (or `ARGB`) buffers on this host (`kCVReturnInvalidPixelFormat`), so that copy swaps red
and blue as it goes into a BGRA buffer (`sim_core::pixels::swap_red_blue_into`, 0.26 ms for a
1080x2400 frame). Frames are only copied when one is encoded.

**Pacing.** The source says when the device presented a frame (iOS: the framebuffer's damage
callback, `Display::watch_frames`; Android: emu's ring announcements) and the capture instant is
stamped then, before any copy. The pacer encodes the newest frame no sooner than one interval
after the previous encode (the fps cap); a frame held back is encoded when its slot comes, so the
last picture of an animation is never lost. On a still screen the last frame is re-encoded every
heartbeat (`Pacing::new(fps, Some(500 ms))`), and a keyframe request on a still screen re-encodes
it at the next slot. Timestamps count from the start of the run and are kept strictly increasing
by at least one 90 kHz tick. `max_size` caps the longest edge (aspect kept, even sides);
VideoToolbox scales on the way in. On Android, `AndroidSource::connect(dir, max_width)` can also
have emu shrink frames by a whole factor before they're sent (`hello <max_width>`).

### Decoding recordings with VideoToolbox (#1055)

The recordings player (`desktop/src/player.rs`) decodes on macOS with VideoToolbox:
`sim_encode::Decoder` over `sim_coresim::videotoolbox::DecompressionSession`, one persistent
`VTDecompressionSession` per stream fed in decode order. H.264 comes from the recording's fMP4
segments (`sim_api::RecordingDecoder` reads `init.mp4` and the samples with `sim_recording::fmp4_read`
and hands Annex B access units with the SPS and PPS before each keyframe); a WebM's VP9 frames go
in as they are, described by a `vpcC` record built from the first frame's profile. Pictures come
out as IOSurface-backed BGRA `CVPixelBuffer`s; frames decoded only to reach a later one are
decoded with `kVTDecodeFrame_DoNotOutputFrame` and make no picture. The player copies each
picture it shows into RGBA (its frame cache and canvas hold RGBA frames); handing the surface to
the canvas without the copy is a follow-up.

VP9 needs the supplemental decoder: `VTRegisterSupplementalVideoDecoderIfAvailable('vp09')`
(macOS 11 on), looked up with `dlsym` at run time and called once per process
(`sim_coresim::videotoolbox::vp9_support`). On an M3 Max with macOS 26.6.2:

- the registration symbol is there;
- `VTIsHardwareDecodeSupported('vp09')` is false before the call and true after it;
- a VP9 session opens, and ffmpeg's libvpx-vp9 output decodes frame for frame (colors checked).

Not checked: an M1, macOS 14, or an Intel Mac. Where VideoToolbox can't open a stream (no VP9
decoder, a missing symbol, a session that fails mid-stream), the player's `Preferred` codec hands
that stream to the host's codec (ffmpeg kept running; OpenH264 on Linux and Windows), and other hosts use the
host's codec only. Tests: `cargo test -p simee-encode --test vt_decode` (H.264 and VP9 made by the
host's ffmpeg at test time: frame count, size, colors, IOSurface backing, a seek from a GOP's
keyframe on the same session; SKIP without ffmpeg) and `cd desktop && cargo test player` (both
codecs through the recording's files and the player's cursor, and the fallback with VP9 made
unavailable).

### Windows: OpenH264

The same `openh264` feature builds on `x86_64-pc-windows-msvc` (#2024): `openh264-sys2` compiles
OpenH264's C++ with the `cc` crate on the runner's MSVC toolchain, and `OpenH264Encoder` and
`Decoder` are the Linux code unchanged (`src/openh264.rs`). It was chosen over Media Foundation's
H.264 MFT because it is one code path and one bitstream on every non-macOS host, needs no COM, and
has the runtime bitrate change already wired; the MFT stays the fallback if a measurement on
Windows (plan: `docs/benchmarks-pending.md`) shows the software encoder too slow at 1080p. The
recordings player's decoder is OpenH264 there too (`sim_api::host_codec()`), so playing a recording
needs no ffmpeg; export and WebM transcode still do.

What is not there yet: a frame source. `AndroidSource` (the display-socket reader) is Unix-socket
code until #250's transport lands, so `simee_encode::available()` is false on Windows and
`stream_start` answers `unsupported` saying so. Nothing here is measured on Windows yet.

### Linux: OpenH264

`OpenH264Encoder` implements the same `Encoder` trait, so `stream::run`, the pacer, the keyframe
re-request after a dropped IDR and `Controls::set_bitrate` work unchanged. It is behind
`simee-encode`'s `openh264` feature (off by default, Linux and Windows); without the feature
`simee_encode::available()` is false there, as before, and everything else builds and tests on
every host. Building with the feature compiles OpenH264's C++ (`g++`); no system library is
needed at run time.

**Streaming from a Linux `simee`.** `stream_start` uses it in a build with the feature forwarded
through `simee-api` and the CLI:

```bash
sudo apt-get install -y nasm g++        # g++ builds OpenH264's C++; nasm is the x86_64 speed-up (below)
cargo install simee --features openh264 # or: cargo build --release -p simee --features openh264
simee serve &                           # streams live in the serving process
simee stream start emulator-5554 --whip-url http://127.0.0.1:8889/phone/whip
```

On Linux the device is an Android one (emu's display socket and frame ring, `AndroidSource`;
iOS simulators run only on macOS, and asking for one fails `stream_start` with that reason). The
settings are the macOS ones: real-time `ScreenContentRealTime`, Constrained Baseline unless the
Main profile is asked for, no B-frames, an IDR at least every `keyframe_interval`, one on every
`KeyframeRequested`, the target retuned on every `BitrateEstimate`, the SPS/PPS cached and put in
front of every IDR, and the heartbeat re-encode on a static screen. A build without the feature
fails `stream_start` with `unsupported: this build of simee has no H.264 encoder; rebuild with
... --features openh264`, leaving nothing running.

**Release builds.** Owner decision, 2026-12-12 (#3657): the Linux and Windows `simee` release
binaries and the Linux desktop ship OpenH264 built from source, the code path above: `release.yml` builds
them with `--features openh264` (#3657), with `nasm` installed on the x86_64 Linux and Windows
runners. Builds from a package manager or `cargo install` need `--features openh264` as above. The
feature
stays off in a plain `cargo build`, because of the C++ toolchain it needs (`g++`, and `nasm` on
x86_64) and because `scripts/check.sh`'s Linux cross-clippy from macOS stops in `openh264-sys2`'s
build script with it on. `simee-api` and `simee` forward the feature (`simee-api/openh264`,
`simee/openh264`) so a packager can turn it on either way, and `simee doctor` reports under
`encoder` whether the build in hand has an H.264 encoder.

**H.264 patents.** OpenH264's source is BSD-2-Clause, but Cisco's H.264 patent license covers only
the binaries Cisco builds and distributes, not a build from source. simee's release binaries compile
the source, so Cisco's coverage does not apply to them, and H.264 patent licensing is the
distributor's and the user's responsibility. The alternative that keeps Cisco's coverage, loading
Cisco's prebuilt `libopenh264` at run time (the `libloading` feature in the table below), is a
follow-up. A packager who needs the license can build without the feature.

**Install `nasm` on x86_64.** `openh264-sys2` assembles OpenH264's SIMD with `nasm`, and without it
silently builds the plain C++: the encoder is 2.4 times slower (61.8 ms against 26.1 ms per
full-size picture, [Encode cost on Linux](#encode-cost-on-linux)). `apt-get install nasm` (CI's
`linux` job does) before the first build; `nasm` appearing later doesn't rebuild anything, so
`cargo clean -p openh264-sys2` after installing it. `simee-encode`'s build script prints a cargo
warning on x86 Linux with the feature when `nasm` isn't found, or when `OPENH264_NO_ASM` is set.
aarch64 needs nothing: its NEON code is assembled by `cc`.

```bash
cargo test -p simee-encode -p simee-api --features openh264
cargo run --release -p simee-encode --features openh264 --example linux_bench
```

**What it matches.** Constrained Baseline (`42c0xx`) or Main (`4d4cxx`, CAVLC, no B-frames); real-time, no frame reordering, one access unit per
picture; an IDR on request (`force_intra_frame`) and every `keyframe_interval`; SPS and PPS in
front of every IDR (the encoder's own are cached, and `ParameterSets::annex_b_access_unit` puts
the cached pair in front of an IDR that came without); Annex B out; a new size (a rotation)
makes a new session that starts with an IDR; `max_size` scales down with even sides and a floor
of 16; `Hardware::Require` is `Error::Unsupported` and `Prefer` runs the software encoder
(`hardware()` is `Some(false)`). A picture the rate control skips comes back as no access unit,
which `stream::run` already treats as a dropped one: a requested IDR that was skipped is asked
for again.

**Where it differs from VideoToolbox.**

- *Screen content mode.* `UsageType::ScreenContentRealTime`, frame skipping on. In a one-off run
  with a temporary switch (not in the tree) on the same synthetic screens at 400x800 and
  1 Mbit/s it gave 41.3 dB luma PSNR with 2 pictures skipped in 4 s; camera mode gave 39.7 dB and
  skipped half of them (at 500 kbit/s: 39.9 dB against 29.4 dB). The cost is that OpenH264 starts an IDR by itself when most of the screen changes at once (an
  app launch): such a unit has `keyframe: true`, SPS and PPS in front, and is counted in
  `Stats::keyframes`. The mode forces scene-change detection on and adaptive quantization and
  background detection off, so the config asks for exactly that (anything else prints a warning
  to stderr from inside OpenH264).
- *Bitrate.* `set_bitrate` is clamped like VideoToolbox's (100 kbit/s to `max_bitrate_bps`) and
  takes effect on the next picture through `SetOption`: the ceiling on spatial layer 0 first (a
  target over the layer's ceiling is refused; `SPATIAL_LAYER_ALL` would set another limit), then
  the target. OpenH264 has no equivalent of `DataRateLimits` (a limit over one second):
  `max_bitrate_bps` is the ceiling a retarget may reach and the encoder's per-layer maximum. With
  `max_bitrate_bps: None` the ceiling is 240 Mbit/s (under level 5.2's maximum, above which
  OpenH264 pulls its ceiling back under the target and refuses it), which is also the most any
  target can be, so an absurd request never fails the stream. The encoder starts with its
  ceiling equal to the starting target (the Rust wrapper can't set it earlier), so the first
  picture is held to it; the real ceiling is set right after.
- *Color.* The frames arrive as 32-bit RGBA or BGRA (emu's ring is RGBA) and are converted to
  I420 in `i420.rs`: BT.709, limited range, each chroma sample the mean of its 2x2 block, and the
  SPS says so (VUI color description), which is what a browser assumes for HD video anyway.
  `max_size` is a box-filter downscale (up to 4x4 taps per output pixel) done on the RGB first; a
  frame at most one pixel larger than the even output size is cropped instead. The buffers are
  reused between pictures, so a steady stream allocates nothing per frame.
  On Linux the stream first asks emu for frames at that size: `hello` with the width whose whole
  shrink factor leaves the longest side at or over `max_size`, as close to it as a whole factor
  allows (never under it: a picture can't be scaled back up). The box filter then only finishes
  the exact size, or runs in full when emu ignores the request. The request follows a rotation:
  frames still in the old shape's size are held back (up to 15) so the encoder restarts once, and
  emu sends its newest frame again at a new `hello` width, so a static screen still shows the
  turned picture.
- *Size.* OpenH264 stops at 3840x2160 (either way up); a larger picture without `max_size` is
  `Error::Unsupported`. Scaling up isn't supported.
- *No hardware.* VA-API, NVENC and V4L2 are not wired (see "Not yet").

**Frame source.** `simee_encode::AndroidSource` exists on Linux too: the same display-socket
reader as macOS (`android_frames.rs`, shared: a thread keeps the newest frame of emu's ring and
the capture instant), with the picture being that frame itself, RGBA, no copy. It works against
a running AVD, including software mode on Linux.

**Choosing it.** Options, from the license and build requirements (checked 2026-11-27) and, where
noted, from running them here:

| Option | License | Build and run | Verdict |
| --- | --- | --- | --- |
| `openh264` crate 0.9.10, `source` feature (OpenH264 as `openh264-sys2` 0.9.10 vendors it) | BSD-2-Clause | `cc` compiles the C++, `nasm` optional; no run-time dependency; builds on x86_64 and aarch64 Linux | **Chosen.** The wrapper has no runtime bitrate API (one `unsafe` call), and building from source means Cisco's patent-license coverage of its own binaries doesn't apply: see the note below. |
| `openh264` crate, `libloading` feature | BSD-2-Clause | Loads Cisco's prebuilt `libopenh264.so`, which has to be downloaded at install time; pure Rust build | Keeps Cisco's patent coverage and needs no C++ compiler, but every user and every CI run needs the library. A follow-up, as another feature with the same `OpenH264Encoder`. |
| `rusty_h264-encoder` 0.17.4 (pure Rust, `forbid(unsafe)`) | BSD-2-Clause | Cargo only | Five months old, rate control is average bitrate with no runtime retarget in its API. One run here, same converted frames through `encode_planes`, 4 Mbit/s, 30 fps: 83 ms per full-size frame on its `Fast` preset and 151 ms on `Balanced`, against 21 ms for OpenH264 (576x1280: 31 and 61 ms against 15). Worth re-checking as it matures; it would remove the C++ build and the `unsafe`. |
| x264 (`x264` crate or a `dlopen` of `libx264`) | GPL-2.0 | System library | A GPL-2.0 encoder in an Apache-2.0 workspace (incompatible); and it is a system package. Not chosen. |
| FFmpeg, GStreamer | LGPL/GPL by build | System libraries | System packages again, and a large surface for one encoder. |
| VA-API, NVENC, V4L2 stateful encoders | n/a | Hardware | Nothing to test on a CI runner or this VM. A follow-up. |

*Patents.* OpenH264's [FAQ](https://www.openh264.org/faq.html) says Cisco covers the AVC/H.264
royalties only for the binary module it ships, which a product has to download when it is
installed; a product that builds the source itself is outside that. The `openh264` feature is
off by default, no release binary of `simee` or `emu` enables it, and nothing links the encoder
unless a build asks for it. Whether to ship an encoder built from source, or to take the
`libloading` route, is the owner's call (default: ship neither).

*Why a feature, off by default.* The OpenH264 build needs a C++ compiler for the target, and
`scripts/check.sh` lints the Linux target from macOS with no C++ cross toolchain: with the
feature on, `cargo clippy --target x86_64-unknown-linux-gnu` from a Mac stops in `openh264-sys2`'s
build script. Checked here by linting
`aarch64-unknown-linux-gnu` from an x86_64 host: it passes without the feature and fails with
`failed to find tool "aarch64-linux-gnu-g++"` with it. So the pre-push hook doesn't build the
Linux encoder; CI's `linux` job does: `nasm` installed, then one `cargo clippy` over the workspace
and one `cargo nextest run` over the crates the feature reaches, both with it and the other
other features on (`tls` and `inspect` are default features). Before pushing a change to `src/openh264.rs`,
`tests/openh264.rs` or the bench, run `cargo clippy -p simee-encode --all-targets --features openh264`
and `cargo nextest run -p simee-encode --features openh264`.

### Encode cost

`scripts/bench/encode.sh` (the `encode_bench` example): 10 s per run with a swipe every 0.7 s
(home screen pages on iOS, the app drawer on Android), medians of 3 rounds, the encoder's
defaults (Constrained Baseline, 4 Mbit/s average, 8 Mbit/s ceiling, IDR every 2 s), 2026-11-27,
Apple M3 Max (Mac15,9), macOS 26.6.2, hardware encoder in every run. Encode latency is from
handing the picture to VideoToolbox until its access unit is out; the picture step is wrapping
the surface (iOS) or the one copy into the pool (Android); CPU is the encoding process (the
capture, the copy, the frame reader) and, apart, the host's `VTEncoderXPCService`. The encoded
rate is bounded by the frames the device presented while swiping, about 48 a second on both, so
the 60 fps cap encodes about 46.

| iPhone 17 Pro, iOS 27.2 | 1206x2622, 30 fps | 1206x2622, 60 fps | 588x1280, 30 fps | 588x1280, 60 fps |
| --- | --- | --- | --- | --- |
| Encoded, fps | 26.8 | 46.4 | 26.9 | 46.8 |
| Encode latency p50 / p95, ms | 17.28 / 17.45 | 17.20 / 17.35 | 6.07 / 6.28 | 6.06 / 6.19 |
| Surface wrap p50, ms | 0.44 | 0.40 | 0.45 | 0.40 |
| Encoding process CPU, % of a core | 2.7 | 4.0 | 2.8 | 4.2 |
| `VTEncoderXPCService` CPU, % of a core | 0.9 | 1.5 | 0.9 | 1.5 |
| Output, kbit/s | 4153 | 4178 | 4142 | 4184 |
| First IDR (start, still screen) / median IDR (moving), KB | 34.2 / 64.6 | 26.2 / 58.1 | 22.2 / 46.8 | 17.3 / 38.3 |

| Android phone, API 36 google_apis, 1080x2400@420, emu | 1080x2400, 30 fps | 1080x2400, 60 fps | 576x1280, 30 fps | 576x1280, 60 fps |
| --- | --- | --- | --- | --- |
| Encoded, fps | 26.9 | 45.7 | 22.1 | 37.3 |
| Encode latency p50 / p95, ms | 14.51 / 14.62 | 14.45 / 14.58 | 5.80 / 5.91 | 5.77 / 5.89 |
| Copy into the pool p50, ms | 0.26 | 0.26 | 0.26 | 0.26 |
| Encoding process CPU, % of a core | 8.5 | 9.8 | 6.9 | 8.1 |
| `VTEncoderXPCService` CPU, % of a core | 0.9 | 1.5 | 0.7 | 1.2 |
| Output, kbit/s | 2508 | 2650 | 3461 | 4100 |
| First IDR / median IDR, KB | 23.3 / 54.9 | 19.1 / 43.4 | 21.5 / 54.7 | 23.8 / 54.7 |

```bash
scripts/bench/encode.sh --udid <booted iPhone>            # or no --udid: it makes its own
scripts/bench/encode.sh --udid <booted iPhone> --max-size 1280
scripts/bench/encode.sh --avd <running AVD>               # or --platform android: its own AVD
```

What the numbers say: at full size a moving iPhone frame takes the hardware encoder about 17 ms
(9.6 ms on a still screen, one 5 s `--still` run), which, with one picture in flight, caps a full-size stream just under
60 fps; capped at 1280 it's 6 ms. The CPU cost is small because nothing is converted on the CPU:
2.7-4.2% of a core on iOS. Android's is higher because the encoding process also reads every
frame emu presents from the ring (about 10 MB each at full size), not because of the encoder.
The tablet and iPad rows are not measured yet.

### Encode cost on Linux

`scripts/bench/encode-linux.sh` (the `linux_bench` example): no device and no emulator, so it
runs on any Linux host. A synthetic app drawer (wallpaper gradient, a grid of colored icons with
text-like labels, scrolled 24 px per picture and back) is rendered up front at 1080x2400 and
presented at 60 fps; the real encode loop encodes it at the cap for 10 s; medians of 3 rounds;
the encoder's defaults (Constrained Baseline, 4 Mbit/s average, 8 Mbit/s ceiling, IDR every
2 s), OpenH264 built with `nasm`, 2026-11-27. Host: a Linux VM, Intel Xeon @ 2.20 GHz, 4 vCPUs,
3.8 GB, Ubuntu 22.04, kernel 6.1.189, rustc 1.99.1, load about 0.8 (the encoder runs on one
thread; its process had 3 other vCPUs to itself). Encode latency is from handing the picture to
the encoder until the access unit is out, and includes the color conversion and scaling; PSNR is
of the luma of the decoded stream against the frame the encoder was given. The screens are
synthetic: a real device's frames will differ in how much they change, and the bitrate and PSNR
follow that, though the time per picture mostly doesn't.

| Synthetic phone screen, 1080x2400 | full size, 30 fps | full size, 60 fps | capped at 1280 (576x1280), 30 fps | capped at 1280, 60 fps |
| --- | --- | --- | --- | --- |
| Encoded, fps | 28.8 | 28.4 | 29.8 | 58.7 |
| Encode latency p50 / p95, ms | 26.1 / 40.9 | 36.5 / 41.8 | 22.4 / 25.9 | 14.2 / 15.5 |
| Color conversion (and scaling) alone p50, ms | 5.1 | 5.1 | 6.6 | 6.6 |
| Process CPU, % of a core | 82 | 99 | 68 | 86 |
| Luma PSNR, dB | 45.2 | 44.9 | 42.6 | 39.5 |
| Output, kbit/s | 2190 | 1638 | 3830 | 3901 |
| First IDR / median IDR, KB | 46.1 / 54.1 | 43.0 / 41.9 | 39.2 / 44.5 | 35.6 / 35.6 |

Phone and tablet on one machine, same method (`scripts/bench/encode-linux.sh --rounds 3`), 2026-11-28.
Host: a Linux VM (a different one from the table above, so compare rows within this table, not with
it), Intel Xeon @ 2.20 GHz, 4 vCPUs, 7.8 GB, Ubuntu 22.04, kernel 6.1.189, OpenH264 built with
`nasm`, load about 1.0. Medians of 3 rounds:

| Synthetic screen | phone 1080x2400, 30 fps | phone, 60 fps | phone capped at 1280, 30 fps | phone capped at 1280, 60 fps | tablet 2560x1600, 30 fps | tablet, 60 fps | tablet capped at 1280, 30 fps | tablet capped at 1280, 60 fps |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Encoded, fps | 27.3 | 24.2 | 29.7 | 58.0 | 23.4 | 23.4 | 29.9 | 50.7 |
| Encode latency p50 / p95, ms | 32.0 / 51.8 | 42.9 / 48.6 | 24.2 / 34.0 | 16.3 / 18.2 | 40.2 / 52.2 | 40.7 / 52.3 | 21.7 / 29.7 | 18.6 / 25.1 |
| Color conversion (and scaling) alone p50, ms | 6.0 | 6.1 | 6.7 | 6.7 | 9.2 | 9.1 | 9.6 | 9.8 |
| Process CPU, % of a core | 96 | 99 | 76 | 97 | 100 | 100 | 68 | 100 |
| Luma PSNR, dB | 45.2 | 44.9 | 42.6 | 39.5 | 48.5 | 48.3 | 47.6 | 47.5 |
| Output, kbit/s | 2006 | 1417 | 3749 | 3883 | 1021 | 995 | 818 | 929 |

A full-size tablet picture costs about 40 ms, so one encoder thread holds it to 23 fps; the cap
(`max_size`, 1280 by default in `stream_start`) is what makes 30 fps. The output is under the
4 Mbit/s target in every column.

Built without `nasm` (`OPENH264_NO_ASM=1`, what a host without it gets, 30 fps, same method):
61.8 ms p50 and 118 ms p95 at full size (13.6 fps, 100% of a core) and 35.0 / 57.9 ms capped
(24.6 fps). With `nasm` the encoder itself is about 2.4 times faster.

```bash
scripts/bench/encode-linux.sh                                # the table above
scripts/bench/encode-linux.sh --fps 30 --max-size 0          # full size only
OPENH264_NO_ASM=1 scripts/bench/encode-linux.sh --fps 30     # without assembly
```

What the numbers say: one thread encodes a full 1080x2400 screen at about 26 ms, so a full-size
stream tops out near 30 fps on this CPU and 60 fps needs the 1280 cap (14 ms, 59 fps, 86% of a
core). Of a full-size picture's 26 ms, 5 ms is the conversion; scaling to 1280 costs 1.6 ms more
and halves the encode. VideoToolbox's hardware encoder takes 14-17 ms per full-size frame on an
M3 Max with almost no CPU (above); the software encoder on this VM costs most of a core. The
process stayed at or under one core in every run (the Rust wrapper always asks for one slice per
picture; using more threads would mean slicing the picture, which this change doesn't try), so
the rest of the host's cores stay free for the guest. Not measured: aarch64 speed (the tests ran there under `qemu-user`, which
says nothing about time), an emu software-mode guest running beside the encoder, and any
hardware encoder.

### Tests

`cargo test -p simee-encode`: Annex B and length-prefixed conversion, the SPS/PPS cache and its
repeat before every IDR, the pacer (fps cap, newest frame kept, heartbeat, keyframe refresh) and
the loop on a fake source and encoder with a fake clock, timestamp monotonicity; on macOS
(`tests/videotoolbox.rs`, synthetic frames, SKIP on a host with no H.264 encoder) Constrained
Baseline and Main, forced and periodic IDRs with their parameter sets, scaling, RGBA input, a
size change, and every access unit decoded with `VTDecompressionSession`. `tests/live.rs` does the
same on a real device's frames (`SIMEE_E2E_UDID=<udid>` or `SIMEE_E2E_AVD=<avd>`), with the SPS
read by `simee-rtc`'s parser.

On Linux, `cargo test -p simee-encode` runs the color conversion and scaling (`src/i420.rs`:
BT.709 primaries, 2x2 chroma means, odd and padded frames, a downscale, flat colors through
every tap count, reused buffers), the display-socket reader against a fake display (a frame taken
once, the newest of several, the count of those it skipped, a closed connection), and the
Annex B parameter-set cache. With `--features openh264`, `tests/openh264.rs` encodes synthetic
screens and decodes every access unit with OpenH264's decoder: Constrained Baseline and Main
(`profile-level-id` read by `simee-rtc`'s parser), forced and periodic IDRs each with SPS and PPS
in front and none on P frames, `max_size` and odd sizes, a rotation (new session, new SPS, IDR),
BGRA and RGBA giving identical streams, BT.709 colors after a lossy round trip, `set_bitrate`
up and down (bytes per picture 1235, 13627 and 413 at 200 kbit/s, 3 Mbit/s and 200 kbit/s again
on noise; with the `SetOption` call removed the second figure is 822 and the test fails), a
picture the rate control skips, the refusals (hardware required, over 3840x2160, a short buffer,
fps 0), a retarget with no ceiling (not held to the starting target, an absurd request held to
240 Mbit/s, the SPS unchanged), and the whole loop on a fake source and clock with the real encoder (the 30 fps cap, an
IDR requested mid-run answered by the next picture, a retarget), and a scrolling screen encoded at 30 and at 60 fps and decoded again, each picture at least 35 dB of luma PSNR from what the encoder was given (the worst of 40 is 40.5 dB; no timing is asserted). The same tests passed on
`aarch64-unknown-linux-gnu` under `qemu-user` (OpenH264 built from source with its NEON code)
and on x86_64 with `OPENH264_NO_ASM=1`.

## Streams from the API (#266)

`crates/sim-api/src/stream.rs` puts the encoder and the publisher behind four methods
(docs/api.md, "Streams"), which the MCP server serves as the `stream` toolset:

- `stream_start` (`device, whip_url, token?, allow_plaintext?(false), fps?(30), max_size?(1280), bitrate?(2500000),
  audio?(false), input?(false), own_encoder?(false)`) → `{stream_id, whip_resource, lease_ttl_s,
  device, shared, fps, max_size, bitrate}` (`max_size` is null at full size, `bitrate` is what the encoder was opened with, `reason` says why `shared` is
  false), plus `input` (boolean) and, when the server refused the channel, `input_note`, when
  `input` was asked for.
- `stream_status` (`stream_id`): the state, the stage timeline and the stats; renews the lease. A
  `level_note` says that the video's H.264 level is above the one the server answered. A browser that
  is the publisher's own peer answers 3.1 whatever it is offered, and an iPad at the default size
  needs 3.2: the stream is sent all the same (#5491), and `max_size: 1000` keeps it within 3.1. Another
  H.264 profile than the negotiated one still ends the stream.
- `stream_stop` (`stream_id`): ends the stream and sends the WHIP DELETE.
- `streams` (`device?`): every stream of the process, without renewing anything.

**What a stream is.** A worker thread runs `simee-encode`'s loop (`VtEncoder` on `IosSource` or
`AndroidSource` on macOS, `OpenH264Encoder` on `AndroidSource` on Linux, a 500 ms heartbeat on a still screen) and connects the publisher on the first
access unit, offering that IDR's own `profile-level-id`, as `examples/publish_device.rs` does.
`stream_start` waits (at most 40 s) for that connection and fails with the reason when it
doesn't come: the URL refused before any request (as `WhipClient::new` checks it: plaintext to a
host that isn't loopback without `allow_plaintext` or with a `token`, another scheme), a 401/403 from the WHIP server ("pass a
valid `token`"), a device that isn't booted, `audio: true` (the Opus track is #265), or a host with
no encoder (macOS has VideoToolbox; Linux has OpenH264 in a build with `--features openh264`, and says how to get it). A failed start leaves nothing behind.
The publisher's `KeyframeRequested` forces an IDR (counted as `pli` or `fir`), `BitrateEstimate`
retargets the encoder, and `Disconnected` ends the stream.

**One encoder per device (#1039).** Streams on one device in a process share one encode
(`simee-encode`'s `hub`, design: docs/design/record-playback.md section 3): the first stream
opens it and the loop runs until the last one stops, each stream receiving every access unit
over a queue of its own (64 units). A stream that joins starts at an IDR (the hub makes one at
once). A stream that falls behind loses units from its queue, asks for an IDR and picks up there,
never holding the others back. The merge:

- **fps and `max_size`** are the opener's. A `stream_start` that leaves them out joins and takes
  them (the result says which: `fps`, `max_size`, `shared: true`); one that asks for different
  values, or `own_encoder: true`, gets an encoder of its own (`shared: false` with a `reason`),
  as before this change. A stream that opens the encoder answers `shared: false` too, with
  the reason that nothing shared it yet.
- **Keyframe interval**: the smallest any attached consumer asks; a viewer's PLI or FIR makes an
  IDR for every consumer.
- **Bitrate**: opened at the opener's. A stream that joins doesn't change it: its answer has the `bitrate` the
  encoder was opened with, and a `bitrate_note` when it asked for another. From there the encoder follows the highest bandwidth estimate among the streams (never below
  the largest floor a consumer set, which streams don't). That is a regression against one
  encoder per stream when two viewers' links differ: the slower one is sent more than its own
  estimate allows, and `own_encoder: true` keeps a private, individually adapted encode for it.
- Sharing is within a process (a stream in another process runs its own encoder; streams live in
  the `simee serve` or MCP process, so that is the normal case).
- **Recordings share it too (#1040).** `record_start` (docs/api.md, "Recordings") subscribes to the
  same hub: beside a stream it adds no encode (one loop and one source connection serve both), and
  it asks for a 1 s GOP and a bitrate floor of 1 Mbit/s while it records. It takes the running
  encoder's fps and `max_size` and is refused with them when it asks for others, the reverse of a
  stream, which gets its own encoder: a recording must not change what a stream shows, and a stream
  must not silently shrink a recording. The tests (`sim-api`'s `record`) count the encode loops and
  encodes with a stream and a recording attached, and, in a Linux build with `openh264`, read the
  synthetic display's connections.

With one stream the loop, pacing and IDR cadence are the old ones, so no benchmark row changes
(`docs/benchmarks.md` has none to move for this). The unit tests count one encode per frame
with two consumers attached (`hub.rs`) and one encode loop per device in `sim-api`; what they
can't cover is a real device's frames through the hub (iOS `IosSource`, Android's `EMUM` path),
which wants a local run.

**Stages and stats.** `stages` lists what the stream reached, in order, each in milliseconds
since the request: `requested`, `first_encoded_frame`, `whip_connected` (the WHIP answer
applied, ICE and DTLS up), `ended`. The first frame comes before the connection because the
offer carries that frame's profile and level. `stats` has `encoded` access units (heartbeats
included) and `sent` ones, `keyframes`, `bytes`, `fps` and `bitrate_bps` (averaged from the first
frame to now, or to the end), the publisher's latest `bitrate_estimate_bps`, the viewers' `pli`
and `fir` requests, and with input the `input_events` delivered and `input_errors`. What a viewer
sees (time to first picture over WHEP) is #268's.

**Leases and ownership.** Streams outlive the call and the connection that started them: one
registry per process (a `simee serve`, which the CLI forwards to, or the MCP server). A stream's
lease is 30 s; `stream_status` renews it, and a thread stops any stream whose lease lapsed
(encode loop first, then the WHIP DELETE), so a crashed client's stream ends within 30 s. A
stream that ended on its own stays listed as `ended`, with its `reason`, until its lease lapses,
and a new stream to the same destination replaces it. There is one stream per device and WHIP
URL; a second `stream_start` for the pair is refused with the running one's id.

**Input.** With `input: true` the publisher is opened with `connect_with_input_or_without`: a
server that refuses the data channel (MediaMTX: `406 unsupported media 'application'`) is offered
the stream again without it, and the stream runs with `input: false` and an `input_note` (in the
`stream_start` result and in `stream_status`, whose `input` is the live state), instead of failing.
Where the channel is carried, the
session's sink maps each event through a `DisplayMap` of the device's `screen` size (the space
`touch` and `swipe` take) and queues one device call to a thread of the stream's own, which runs
it through the method table (so the publisher's thread never waits on a device):

| Event | Device call |
| --- | --- |
| `touch` down/move/up | `touch` at the mapped pixel; `cancel` is an `up` where the finger was |
| `key` down | `key {usage}` (a press; the `up` adds nothing) |
| `text` | `type {text}` |
| `button` press | `button` (`home`, `power` → `lock`, `volume_up`/`volume_down`, `back`, `app_switch` → `recents`, `menu`, `assistant` → `siri`, iOS) |
| `button` down … up | `button` with `hold_ms` the time it was held (10 ms to 10 s), on the `up` |
| `rotate` | `rotate {orientation}` (iOS); the screen size is read again so later points map onto the new shape |
| `fold` | `fold {posture}` (`half_open` → `half-opened`, `open` → `opened`) |
| `wheel` | a `scroll` at the point by the deltas scaled to device pixels: on an iPad's main screen a trackpad scroll through the pointer service (the pointer moves to the point first; `via: wheel`), elsewhere drags held still before each lift; either way nothing flings; wheel events behind a scroll still waiting add to it, so a trackpad never fills the input queue; a merged wheel event keeps the first event's (x, y), and the sum stops at what one scroll plans (`scroll::max_delta`: half of `MAX_STROKES` strokes of a quarter side each, per axis), the excess dropped |

The frames, and so the points, are upright on iOS and Android alike. When the device is turned or
folded by anyone else, the first keyframe of the new shape has the screen size read again. A point
from a frame of another shape (the device rotated while it was in flight) is refused
with a `sink` error, except a lift, which lifts where the finger was. One touch at a time: a
second pointer is refused (the device methods are single-pointer). Android refuses `rotate` to an
orientation (its `rotate` turns 90° per call) and the assistant button. A device call that fails
counts in `input_errors` (with `last_input_error`); the viewer's `ack` means the event was queued.
Stopping the stream lifts anything still down.

**CLI.** `simee stream start|status|stop|list|watch` (docs/cli.md) calls these methods on a
running `simee serve`. It never runs in-process, even with `--in-process`: a stream dies with its
process without sending its DELETE, so with no server it refuses and says so. `watch` renews the
lease (a `stream_status`) every `lease_ttl_s / 3`, prints one line per renewal, stops the stream
on Enter, and exits with an error when the stream ended on its own. Ctrl-C ends `watch` without a
stop (the CLI has no safe signal hook; the server's lease reaper deletes the resource within
30 s). The token comes from `--token-file` or `SIMEE_STREAM_TOKEN` and is never printed.
`stream_cli.rs` has the tests: argument parsing, the no-server refusal, and the watch loop's
renew and stop against a fake client.

**Desktop: the Share control.** `desktop/src/share.rs` calls the same methods from the desktop,
in the desktop's own process, on a thread of its own. The toolbar's Share button (and Share and
Copy share URL in the Tools pane's "Screen, streaming and logs" section and the palette) is there
for every iOS and Android device on the main window's stage, at every form factor. It starts a
`stream_start` of that device to `SIMEE_SHARE_WHIP` (`{device}` stands for the device's name as
one lowercase path segment) or, when that variable is unset, to
`http://127.0.0.1:8889/{device}/whip` (a MediaMTX on this host, as `scripts/mediamtx.sh` runs it). A
plate over the stage, above the record button, shows the state (Starting…, Live, Stopping…, or
Can't share with the API's reason). While the stream is live it also shows the WHEP URL a viewer
plays, with Copy and Stop. A second press stops it (`stream_stop`). While a stream runs, the desktop
renews its lease with `stream_status` every 10 s, and a stream that ended by itself (a peer gone,
a lapsed lease) shows as failed with the reason. Streams keep running while the stage shows
another device, and they end with the app. Share quality (Tools pane and palette) opens a picker
of Low, Standard, High and Custom frame rate, size and bitrate. A choice applies to the next stream
only, never one already running, and it is not saved: it lasts for the window's session and starts at Standard. Where the host can't encode (an iOS device on Linux,
or a Linux build without `openh264`), the start fails and the plate says why. A popped-out device
doesn't share from its own window yet. The control's states (idle, starting, live, stopping,
failed) are `share::Machine`, tested on its own and through the worker against a fake API. The
`share-*` `--snap` scenes draw it.

**Tests.** `cargo test -p simee-api stream::` runs every method on fakes, with no network and no
device: `simee-encode`'s own loop over a fake source and encoder, a fake WHIP publisher that logs
each POST and DELETE (and can refuse with a status), a fake device input, and a fake clock for
the leases. They check the start (the offered profile and token, the encoder settings), the
stage order, a lapsed lease stopping the stream and deleting its resource, the duplicate refusal,
stop sending the DELETE, the refusals leaving nothing behind, keyframe requests and estimates
reaching the encoder and the stats, a peer disconnect, the input mapping (touch through the
downscale, keys, text, a held button, a scroll, a rotation re-reading the screen, the second
finger refused, the lift on stop), and that docs/api.md has each method's row as the table writes
it. With `--features openh264` on Linux, `cargo test -p simee-api --features openh264 linux_media`
runs the real media path on a fake emulator display socket: an Android target's frames through
OpenH264, a requested IDR with its SPS/PPS in front, heartbeats on the static screen, every access
unit decoded; an iOS target and a missing display are refused with a reason. A real stream end to
end, played by Chromium over WHEP, is [the next section](#chromium-playback-tests-268).

## In a browser without a media server (#1175)

`simee mcp --http` serves a device's video to the MCP App device view (`device_view`) itself, with
no MediaMTX or WebRTC between: H.264 from the device's shared encoder, in length-prefixed envelopes
on one HTTP response, decoded by the page with WebCodecs onto a canvas.

```text
device -> sim_encode::hub (shared encoder) -> sim_api::video::Feed -> sim_recording::avcc_stream::Framer
       -> GET /stream.avcc?t=<ticket> (simee-mcp) -> fetch() body -> VideoDecoder -> <canvas>
```

**The wire format** (`sim_recording::avcc_stream`). Each envelope is a 4-byte big-endian payload length,
a 1-byte tag, then the payload. The response's type is `application/vnd.simee.avcc-stream`.

| Tag | Payload |
| --- | --- |
| 1, config | An `avcC` record (`AVCDecoderConfigurationRecord`, 4-byte NAL lengths), the decoder's `description`. Sent before the first IDR, and again before an IDR whose SPS or PPS changed (a rotation, a new size) |
| 2, key | An 8-byte big-endian presentation time in µs, then one IDR access unit as a length-prefixed sample (no SPS, PPS or delimiters) |
| 3, delta | The same, for any other access unit |
| 4, end | Why the stream ended, as UTF-8 text (the device shut down, the server is stopping); nothing follows |

The encoder's Annex B units become "avc"-format chunks with the parameter sets out of band, the
format WebCodecs' H.264 registration defines with a `description`, and the one every engine's
decoder takes (an "annexb" chunk needs no description but must carry its SPS and PPS in-band, and
its support is newer). The page builds the `codec` string `avc1.PPCCLL` from the record's profile,
compatibility and level bytes (RFC 6381), and configures with `optimizeForLatency: true` (a hint
to keep few chunks inside the decoder). A decoder takes a key chunk first after `configure`, so
nothing is sent to a viewer before an IDR, and after the viewer lost units nothing until the next
one (`Framer`). The JPEG "seed" some viewers send first is not here: a new viewer's first unit is
an IDR the server asked for when it joined.

**The server** (`crates/sim-mcp/src/viewer.rs`, routed in `http.rs`):

- **Tickets, not tokens.** The view runs in the host's sandboxed frame, from the host's origin, and
  never sees the bearer token. A `device_view` call over HTTP returns `stream.url`, with a ticket
  of 256 random bits naming that one device; the ticket holds the calling client's policy-guarded
  backend, so opening the stream is checked against the same policy as a `screenshot` of the
  device. A ticket lasts 10 minutes unused (using it keeps it) and one hour at most, is bound to the credential of the call that made it (checked on every claim and, every second, while the stream runs), and at most 64 are kept. The view backs off (0.5 s, doubling) when its decoder falls behind, counts those reconnects toward its 3 retries, and then polls screenshots. It shows
  video only: input still goes through the tools. The stream answers any `Origin`
  (`Access-Control-Allow-Origin: *`; a ticket is no ambient credential, so another page gains
  nothing without one) and checks `Host` as the MCP endpoint does (DNS rebinding). A browser's
  private-network preflight (`OPTIONS`) is answered. The App resource's CSP names the server's
  origin in `connectDomains` and nothing else.
- **An IDR first.** Each viewer subscribes to the device's shared encoder (the one a stream or
  recording runs, at its fps and size, or a new one at the defaults), and joining asks for an IDR.
- **Backpressure.** A viewer's queue in the encoder hub holds 8 units: a viewer that falls behind
  loses units there, the hub asks for an IDR and holds the rest back until it, so the viewer skips
  ahead instead of watching a picture that falls further behind. A write that blocks for 2 s (a
  viewer that stopped reading) ends that stream and frees its subscription, and so does a unit that takes
  over 10 s to send (a viewer that reads a little now and then); the server's stop and the ticket's end are looked at
  within a unit too, and a stream that ends there ends without an `end` envelope. At most 8 streams run
  at once (503 past that).
- Over stdio there is no stream: the view polls `screenshot` once a second, as before.

**The page** (`crates/sim-mcp/src/app.html`) shows a screenshot at once, then starts the stream;
its first decoded frame replaces the picture. It keeps at most 8 chunks waiting in the decoder: past
that it reconnects, and the new connection starts at an IDR (the server's rule), so a slow decoder
catches up at once. With no frame within 3 s, a refused stream, a decoder error or no WebCodecs (it
needs a secure context), it goes back to polling screenshots; a stream that had shown frames and
then ended is tried again up to 3 times in a row. Taps map from the canvas to the device's pixels
as they did from the screenshot.

**Tests.** `sim_recording::avcc_stream`'s unit tests (the config before the first IDR, again only on new
parameter sets, waiting for an IDR after a loss, refusals, a reader fed a byte at a time);
`simee-mcp`'s `viewer` and `http::tests::stream` over loopback sockets with a fake encoder (a
ticket from `device_view`, the CSP, config and IDR first and in order to a foreign origin, refusals,
503 without video, a viewer that stops reading dropped and its feed released); `sim_api::video`
(an IDR first for a viewer joining a running encoder); and `simee-whep-tests`' `mcp_view` in
headless Chromium (below).

Sources: [WebCodecs](https://www.w3.org/TR/webcodecs/) (`VideoDecoder`, a key chunk first after
`configure`, `decodeQueueSize`, `optimizeForLatency`, secure contexts only), the
[AVC (H.264) WebCodecs registration](https://www.w3.org/TR/webcodecs-avc-codec-registration/)
("avc" with a `description` against "annexb"), RFC 6381 §3.3 (the `avc1` codec string) and the
MCP Apps specification's `_meta.ui.csp` (`connectDomains`).

**What the first runs showed** (Linux VM, 4 vCPUs, Chrome 158 headless, OpenH264 on the dev
profile, the 360x640 synthetic device, 2026-12-02; a host not held quiet, so observations and not
[benchmarks](benchmarks.md) rows): the page drew its first frame 118 ms after its fetch on a still
screen (178 ms after the tab was opened), and a color change on the device reached the canvas in
73 ms. The done-when numbers of #1175 are for an iOS 27.2 device on a Mac and go in
docs/benchmarks.md under the quiet-host protocol once measured there.

## Chromium playback tests (#268)

`crates/sim-whep-tests` (`simee-whep-tests`, not published) plays simee's stream in a real browser.
A synthetic device is published over WHIP to a real MediaMTX, a headless Chromium plays it over
WHEP on the DevTools protocol, and the page's own report decides: the video element's
`totalVideoFrames` and decoded size, the `inbound-rtp` stats, and a sample of the picture on a
canvas. Nothing is mocked between the device's frame socket and the decoder.

```text
FakeDisplay (display.sock) -> AndroidSource -> OpenH264 / VideoToolbox -> Publisher -> MediaMTX
                                                                          -> Chromium (WHEP player page)
```

- **The synthetic device** (`simee-android`'s `synthetic_display`) is an emulator's display socket (the `sim_core::stream`
  protocol) serving a 360x640 screen the test controls: a flat color that can change (one frame),
  a bar that can animate (a frame every 1/30 s), or stillness. The stream reads it with the same
  `AndroidSource` a real Android device uses and the same encode loop `stream_start` runs
  (`publish.rs`: pacing with a 500 ms heartbeat, PLI to an IDR, bandwidth estimates to the encoder),
  so what differs from a device is only the emulator.
- **Chromium** (`chrome.rs`, over `simee-api-core`'s `browser`, which `prototype_run` uses too): headless (`--headless=new`) on a temporary profile with
  `--autoplay-policy=no-user-gesture-required`, found through `$CHROME_BIN` or `chrome`,
  `google-chrome`, `chromium` on `PATH`. `--no-sandbox` is on (containers, root and recent Ubuntu
  refuse the sandbox's user namespaces; the pages are the tests' own and talk to loopback), and
  `WebRtcHideLocalIpsWithMdns` is off so the browser's candidates are loopback addresses MediaMTX
  can use. The DevTools client is blocking
  (no async runtime), one connection driving every tab through flattened sessions, over the
  debugging pipe (`--remote-debugging-pipe`, no port). The
  browser is asked to close and its process group, by the PID that was spawned, killed, and its profile removed, on drop; a failing test
  prints the pages' console and Chromium's stderr.
- **The player** (`player.js`) is a minimal WHEP client (POST an SDP offer, `201` with the answer;
  DELETE on stop) that records stage times on the clock the Rust side uses (epoch milliseconds, same
  host) and returns snapshots; it judges nothing.
- **Chrome for Testing** is what CI runs: `scripts/chrome-fetch.sh` downloads the pinned build
  (158.0.8127.88) for this host, checks its SHA-256 against the pin on every run and unpacks it
  only from a verified archive (Google publishes no checksums; the hashes were taken from the
  archives at the pin). Its WebRTC decodes H.264 (`42e01f`, Constrained Baseline, which is
  what `stream_start` offers). By hand: `export CHROME_BIN=$(scripts/chrome-fetch.sh)`.

| Test | What it checks |
| --- | --- |
| `the_first_frame_decodes_at_the_streams_size_and_frames_keep_advancing` | The first decoded frame inside a 10 s budget; the video element and `inbound-rtp` both report the stream's 360x640; `totalVideoFrames` rises by 30 while a 30 fps device animates, with no freeze of 5 s or more, no corrupted frames, a keyframe decoded and under 2% of packets lost |
| `a_change_on_the_device_reaches_the_pixels_the_browser_shows` | A still blue screen is blue in the canvas sample; the device draws orange everywhere and the sample turns orange within 5 s (116 ms on the first run), and blue again |
| `a_late_joiner_on_a_still_screen_decodes_a_keyframe` | After 3 s of heartbeats only, a second viewer decodes its first frame inside the budget, on an IDR encoded after it asked to join, at the stream's size and showing the screen's color |
| `the_stages_from_start_to_first_decoded_frame_are_in_order_and_inside_the_budget` | Five runs (`SIMEE_WHEP_RUNS`) of requested, first encoded frame, WHIP connected, WHEP connected, first decoded frame (the first three are `stream_status`'s own stage names): in order, p95 of the total inside the budget; p50, p95 and max per stage |
| `a_stalled_stream_is_seen_as_frozen_while_the_device_animates_and_a_reconnect_recovers` | The publisher drops its access units (a stalled network) while the device keeps animating: the frame counter stands still for 1.5 s and is reported frozen; with the stall over, a new WHEP session (what a player does on a freeze) decodes again and keeps advancing |
| `mcp_view::the_view_decodes_the_device_with_webcodecs_and_shows_a_change` | No MediaMTX: `device_view` over `simee-mcp`'s HTTP transport gives a ticket, the view's own page (`app.html`, in a fake MCP Apps host) decodes `/stream.avcc` with WebCodecs, the canvas is the device's size and color, a color change reaches it within 5 s, and 30 more frames arrive while it animates with no screenshot polled; `latency.json` has the page's first-frame and change times |
| `mcp_view::a_refused_stream_falls_back_to_polling_screenshots` | A forged ticket is refused (403) and the view goes back to polling `screenshot` |
| `prototype_page` (its own file, Chromium only, no encoder) | A page `prototype_export {format: web}` writes, opened from disk: the script draws the spec's text and image in the frame, a spec full of markup stays text, rotate and the screen list work, and the page asks for nothing but itself. The live page of `prototype {action: serve}` loads it again when the revision changes |

Each test prints `SKIP` without its pieces (no encoder or DTLS backend in the build, MediaMTX or
Chromium; the `mcp_view` tests need only the encoder and Chromium, `prototype_page` only Chromium), unless CI says they must be there: `SIMEE_REQUIRE_CHROME` fails an `mcp_view` test that would skip,
`SIMEE_REQUIRE_MEDIAMTX` one of the others. The `mediamtx` job and `lint-test` set both; `linux`, which has no
MediaMTX, sets the first on a pull request (not on the Fly runners, whose image has no Chromium), so there the `mcp_view` tests can't
pass by skipping (#4588). A test starts its own MediaMTX and Chromium (about 1 s) and runs one at a
time (a process-wide lock for `cargo test`, a test group of one in `.config/nextest.toml`).

```bash
export MEDIAMTX_BIN=$(scripts/mediamtx-fetch.sh) CHROME_BIN=$(scripts/chrome-fetch.sh)
cargo test -p simee-whep-tests --features openh264   # Linux: OpenH264
cargo test -p simee-whep-tests                       # macOS: VideoToolbox and CryptoKit
```

On Linux the `openh264` feature turns on `simee-encode`'s OpenH264
(a C++ build, off by default so the Linux target still lints from macOS; `tls` and `inspect`, aws-lc's C, are on by default, and that cross-clippy skips them with `--no-default-features`); without it the tests
skip and the crate's unit tests (the DevTools message routing, the fake display's frames, stage
percentiles, freeze detection) still run.

**Artifacts.** Each test saves JSON under `SIMEE_WHEP_ARTIFACTS` (default `target/tmp/whep`), a
directory per test: `inbound-rtp.json` (every snapshot's `inbound-rtp` report and the video's
frame counters, with the bitrate between samples), `pixel-change.json`, the late and early viewers'
`inbound-rtp` series, `freeze.json`, `stages.json` and `stages.txt` (the table). CI uploads them as
`whep-linux` (the `mediamtx` job) and `whep-macos` (`lint-test`).

**CI cost and scope.** A browser to download and about a minute of video is too much for every
pull request, so both jobs run the tests only when `scripts/ci-scope.py changes` prints
`streaming=true` (and on main, manual runs and when it can't scope): a change to a workspace crate
the tests build or run (`simee-whep-tests`, `simee-rtc`, `simee-encode`, `simee-core`,
`simee-emu-avd`, `simee-android`, `simee-coresim`, and since the device view's test `simee-mcp`
and `simee-api`, derived from the manifests), to `tests/mediamtx/`,
to the MediaMTX and Chrome fetch scripts, to `Cargo.lock`, to `.config/`, or to what every job reads
(`ci.yml`, the actions, `Cargo.toml`). Docs, the desktop and other crates leave it false. On macOS
the tests are a step of their own after the crate list (the list still names the crate: `ci-scope.py
check` requires it), so another crate's flaky test neither stops them nor is stopped by them. The
~200 MB Chrome archive is restored on macOS from one cache entry per pinned version (the
`.github/actions/chrome` action; saved from main only, so pull requests don't add 200 MB each);
Linux downloads it every time. Either way it is checked against its SHA-256. On Linux nextest runs them one at a time with a 60 s slow
period and three terminations' patience (`.config/nextest.toml`), and the `ci` profile retries a
failed test once (reported as flaky), so a hung browser costs minutes, not the job's budget. The
DevTools handshake has its own 10 s timeout and a killed browser takes its whole process group
(renderers, GPU process) with it.

**What the first runs showed** (this crate's first runs: Linux VM, 4 vCPUs, MediaMTX v1.19.2,
Chrome 158, OpenH264 on the dev profile, 2026-11-29, a host not held quiet, so these are
observations and not [benchmarks](benchmarks.md) rows):

- The decoded stream is 360x640 at 28 to 30 fps with no packets lost on loopback, at about 15 to
  65 kbit/s for a flat color with a bar.
- **MediaMTX asks the publisher for a keyframe every 2 s, and does not pass on a viewer's PLI.**
  Chromium sends PLIs (nine in the first second, in the `inbound-rtp` report) while it waits for
  its first IDR, and the publisher saw none of them: its keyframe requests arrived at 2.2 s, 4.2 s,
  6.2 s after it connected, whenever the viewers were. So a viewer that joins a still screen waits
  for the next of those: the stage runs' first decoded frame came at p50 2.2 s after the start
  request (WHEP connected at 0.45 s, the rest waiting for the IDR), a late joiner's 0.8 s after
  its request, and a reconnect's 2.0 s. The heartbeat keeps a still screen alive and the IDR on
  request is immediate (10 to 120 ms after MediaMTX's request), so the wait is MediaMTX's
  interval; shortening it would take a shorter `keyframe_interval` in frames of a still screen, or a
  media server that relays PLI. Not changed here.
- A device change reaches the page's pixels in about 120 ms on loopback (color change, encoder
  scene-cut IDR, decode, canvas).
- The report's `freezeCount` and `totalFreezesDuration` stayed 0 through a 1.5 s stall: Chromium
  counts a freeze when the next frame arrives after the gap, and the stalled session never gets
  one. So freeze detection reads the video element's frame counter (`timeline::frozen_for_ms`).

## Not yet

- **STUN and TURN.** A media server on another host must be reachable from this one by UDP. The offer has one host candidate (the address the host routes to the
  endpoint from, or `local_ip`); no server-reflexive or relay candidates, and the `Link` headers
  of RFC 9725 §4.6 (ICE servers) are not read. Trickle ICE is in the client but the publisher
  doesn't need it with host candidates gathered up front.
- **Linux in CI.** The `linux` job runs the publisher's end-to-end tests but those that need MediaMTX;
  the `mediamtx` job runs them all, and macOS's `lint-test` runs them with Apple's DTLS and MediaMTX.
- **Reconnects.** A publisher reports `Disconnected`; publishing again is a new publisher with a
  new WHIP resource. A stream whose peer disconnects ends (`state: "ended"`); starting it again is
  the client's `stream_start`.
- **Stream input gaps.** Multi-touch, key chords (a modifier held while another key is pressed:
  `key` presses one key), and a target orientation on Android aren't wired to devices yet.
- **Sharing from a pop-out.** The desktop's Share control is in the main window only; a device
  in a window of its own is shared after it moves back.
- **Linux hardware encoders** (VA-API, NVENC, V4L2) and a faster software path: OpenH264 runs one
  thread (one slice) per encoder, a full-size stream tops out near 30 fps on the VM measured, and
  the color conversion is single-threaded. The Linux encoder is behind the `openh264` feature
  (`scripts/check.sh` doesn't build it; CI's `linux` job does), and `libloading` (Cisco's binary,
  with its patent coverage) isn't offered.
- **A Linux `simee` that streams out of the box.** `stream_start` works on Linux only in a build
  with `--features openh264` ([why it's opt-in](#linux-openh264)); the release binaries don't have
  it. Not yet run: a stream from a real emulator's frames on Linux (the tests use a fake display
  socket, and the bench synthetic screens).
- **Pipelined encoding.** One picture is in flight at a time, so a full-size iPhone stream can't
  quite reach 60 fps (17 ms per moving frame); submitting the next frame before the previous one
  is out would lift the rate, not the latency.
- **iOS frames without callbacks.** `IosSource` follows `Display::watch_frames`, re-checks the surface
  seed 1, 1, 2, 4, 8 and 16 ms after a callback that saw no change (`seed_watch.rs`), and polls the seed
  when no callback is registered or callbacks stop matching changes. Tested with fakes only: no installed
  runtime (26.5, 27.1, 27.2) turns callbacks off, and the encode rows haven't been re-run with it.
  `SIMEE_ENCODE_NO_CALLBACK=1` (read once, when the first iOS capture source starts; unset, empty, `0`, `false`, `no` or `off` leave
  callbacks on) makes the encoder register none, so a device lane can run the polling path live.

- **The device view's stream** (#1175): measured only on Linux with the synthetic device. Not yet:
  the iOS 27.2 first-frame and change-to-page numbers on a Mac under the quiet-host protocol,
  VideoToolbox's low-latency rate control and a bitrate scaled to the frame size (measured with
  `scripts/bench/encode.sh`), a view on another host than the server (a wildcard bind names its
  loopback address in the URL, so such a view polls), and hosts whose browser blocks a page from
  reaching a loopback address (Chrome's local network access permission, Safari's mixed content
  rules for `http://127.0.0.1` from an `https` page): their view polls.
- **Playback tests beyond the synthetic device.** The Chromium tests run a synthetic screen on
  loopback; a real device's frames are #269's. They run in Chromium only (no Firefox or WebKit),
  with no network impairment (loss, delay, a bitrate limit), and on Unix hosts: the crate is empty
  on Windows, whose hosts have no Android emulator frames yet. The browser side of input over the
  data channel (#271) is not tested: MediaMTX doesn't relay it ("Input over a data channel").

## The plan (#262)

| Issue | What |
| --- | --- |
| #263 | `sim-encode`: VideoToolbox H.264 straight from the IOSurface on macOS, OpenH264 on Linux behind a feature (hardware encoders on Linux still to come); it answers `KeyframeRequested` and `BitrateEstimate` |
| #264 | `sim-rtc` |
| #265 | An Opus audio track |
| #266 | Start, watch and stop streams from the API, MCP, CLI and desktop |
| #267 | A MediaMTX harness for tests and CI |
| #268 | Chromium WHEP playback tests: first frame, pixel change, late join, stage timings, freeze and reconnect (`sim-whep-tests`, [above](#chromium-playback-tests-268)) |
| #269 | WHEP tests on every form factor |
| #270 | Latency, encode cost and bitrate per form factor, against AutoMobile |
| #271 | Input from the browser over a data channel: the `simee-input` protocol and `InputSink` in `sim-rtc` (wiring to devices is #266, the browser test #268) |

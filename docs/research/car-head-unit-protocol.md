# simee's own head unit: the protocol slice

Issue [#2244](https://github.com/auto-mobile-oss/simee/issues/2244). Owner decision, 2026-12-11:
"simee should build its own head unit and explore additional options." The earlier finding (PR
#3206, `car-head-unit-arm64.md`) still holds: the phone's Android Auto app trusts only Google's
Automotive Link root. So `crates/sim-aap` ships **no** certificate and no key, from Google or from
any project that published one (aasdk, OpenAuto, the DHU). The head unit presents the user's.

## What the user supplies

| Variable | Holds |
| --- | --- |
| `SIMEE_CAR_CERT` | path to a PEM file: the head unit's certificate chain |
| `SIMEE_CAR_KEY` | path to a PEM file: the matching private key |

`credentials::Missing::explain` is the text `car_start` shows when either is unset: what is
missing, why simee can't supply it, and the way out (the Desktop Head Unit,
`emu -provision-dhu -accept-licenses`). Wiring it into `car_start` is a later slice.

## What this slice builds (`crates/sim-aap`)

Pure protocol logic and a blocking driver over any `Read + Write`; no device is needed to test it.

| Part | Where | Notes |
| --- | --- | --- |
| Frames | `frame.rs` | `[channel][flags][size u16 BE]`, plus a `u32` total on a first frame that continues; flags first=1, last=2, control=4, encrypted=8; payloads split at 0x4000; reassembly per channel, 4 MiB cap |
| Version | `control.rs` | the head unit offers 1.1 first; a refusal is `Error::VersionMismatch` |
| TLS | `tls.rs`, `session.rs` | rustls (already a workspace dependency, on aws-lc-rs: no new dependency), as the TLS *client* with the user's certificate, TLS 1.2 only; the handshake rides in `SSL_HANDSHAKE` control messages; then the head unit sends `AUTH_COMPLETE`; later frames are one TLS record each |
| Service discovery | `discovery.rs` | identity, sensor, video, input and audio descriptors, as the published `.proto` files number them |
| Control channel | `control.rs` | answers discovery, channel open, ping and shutdown |

Choices:

- **TLS 1.2 only.** The published head units name the TLS 1.2 client method. It also matters in
  rustls: in TLS 1.3 the client finishes before the server has checked its certificate, so a phone
  refusing the certificate would not fail `connect`. The test pins this.
- **The phone's certificate isn't verified**, as in the published head units (the protocol doesn't
  authenticate the phone to the head unit; the link is a USB, adb or loopback stream). The
  handshake signatures are still checked. `tls.rs` is the one place verification is off.
- **Hand-written protobuf** (`proto.rs`, varints and length-delimited fields): the messages are a
  few fields each, so no code generator or runtime is added.

## Tests

`tests/head_unit.rs` runs the head unit against a fake phone in the same process: a rustls
*server* that requires a client certificate chaining to a per-run test authority, over an
in-memory stream. It checks the whole path (version, handshake, authentication, discovery, ping,
channel open and refusal, a 70 000-byte message each way through encrypted fragments, shutdown),
and that a self-signed head unit is refused, a refused version is reported, and a phone hanging up
mid-handshake is reported as a certificate refusal. Frame bytes in `frame.rs` are hand-built from
the published layout, not captured from a phone. **Nothing here has run against a real phone**:
interop (the TLS parameters a real Android Auto app accepts, field details this slice sends) is
unverified until a user's certificate and a phone are available.

## Sources read, and what was copied

Read only as protocol descriptions, to learn the wire format and field numbers:

- aasdk (<https://github.com/f1xpl/aasdk>, GPL-3.0): the `.proto` files for the service discovery
  response, channel descriptors, sensor, AV, input, audio and video configs and the control
  messages; the control message id enum; `FrameHeader`, `FrameSize`, `MessageOutStream` and
  `Cryptor`/`SSLWrapper` for frame layout, per-frame encryption, the 0x4000 split and the TLS
  client role.
- An open phone-side project's certificate notes, cited in `car-head-unit-arm64.md`.

No code, certificate or key from either was copied; `sim-aap` is written from the field numbers
and layouts (facts about a wire format) and is under the workspace license (Apache-2.0, the root `LICENSE`, which the crate's `LICENSE` links to).

## Not in this slice (`Part of #2244`)

- video: H.264 into the car pane (AV channel setup, start, ack, frames);
- touch input and key events on the input channel;
- sensor data (driving status and night mode) on the sensor channel;
- audio sinks and audio focus, navigation focus, voice sessions;
- the `car_start` driver: an API method, the CLI, and the choice between this head unit and the DHU;
- the other options the owner asked to explore (the DHU under FEX-Emu or box64, aasdk/OpenAuto built
  for arm64, wireless projection, Android Automotive images, the DHU in an x86_64 guest).

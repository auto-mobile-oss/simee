# crates/sim-encode: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the H.264 encoder (safe; its FFI is `sim-coresim`'s `videotoolbox.rs` behind the `videotoolbox` feature, and `openh264.rs`'s one call): `annexb.rs` (length-prefixed to Annex B, SPS/PPS before every IDR)

- `android_frames.rs` (the display-socket reader both platforms' `AndroidSource` use; on macOS `SurfaceLink`, the emulator's IOSurfaces for any display client, the desktop's included)
- `build.rs` (a cargo warning when the feature builds OpenH264 on x86 without `nasm`, 2.4x slower)
- `config.rs` (what an encoder is asked for: profile, hardware preference, size, rate and bitrate)
- `examples/encode_bench.rs` (scripts/bench/encode.sh)
- `examples/linux_bench.rs` (scripts/bench/encode-linux.sh). CI's `linux` job lints and tests the crate with `--features openh264`; `scripts/check.sh` doesn't.
- `examples/publish_device.rs` (a device to WHIP). Linux and Windows: `openh264.rs` (`OpenH264Encoder`, OpenH264 built from source, behind the off-by-default `openh264` feature so the Linux cross-clippy from macOS needs no C++ toolchain)
- `highlight.rs` (`HighlightSource`: a CPU-picture source with the device's live highlight shapes drawn on a copy, #2525; Linux's `AndroidSource`)
- `hub.rs` (one encoder per device shared by every subscriber (WHIP streams, recorders): `Hub` runs the loop while subscribed and fans each access unit out as an `Arc`)
- `i420.rs` (BGRA/RGBA to BT.709 I420 and the `max_size` downscale, on reused buffers)
- `linux_source.rs`
- `mov.rs` (`MovWriter`: a QuickTime `.mov` of intra-only frames at an exact rational rate, #3004)
- `offline.rs` (`RgbaEncoder`: RGBA pictures to access units on the host's encoder for a file made frame by frame, #2155)
- `pacing.rs` (fps cap, idle heartbeat, strictly increasing PTS)
- `prores.rs` (`encode_frame`: Apple ProRes 4444 in pure Rust from 16-bit RGBA, a take's master file, #3004; its tests decode with ffmpeg where it is installed)
- `run_frames.rs` (`RunFrames` and `RunSource`: the frames of an app that runs on the host itself (`host_app`), in memory it shares with simee, encoded where the app drew them; its tests, with an app's side of it, in `run_frames_tests.rs`; #6477)
- `seed_watch.rs` (deciding when an iOS framebuffer has a new frame: the device's frame callback when it fires, the surface seed when it doesn't, pure over a `Probe`)
- `source.rs` (`IosSource` wraps the framebuffer IOSurface, `AndroidSource` copies emu's ring frames into an IOSurface pool; macOS)
- `stream.rs` (the loop: `Source`, `Encoder`, `Controls`)
- `vt.rs` (`VtEncoder`, `Decoder`; macOS)

# Record and playback spike: VideoToolbox VP9 decode, seek, and ffmpeg per host (#1063)

Findings for the record/playback design ([#1031](https://github.com/auto-mobile-oss/simee/issues/1031),
`docs/design/record-playback.md` sections 5 "Tool"/"License" and 7 "The player"/"Decode", in
[#1029](https://github.com/auto-mobile-oss/simee/pull/1029)). This file is the design's "Findings" section
until that PR lands; merge it in there then. The numbers are inputs to the benchmarks issue, not
published rows.

## Decision

- **Decode path on macOS: VideoToolbox, for both VP9 and H.264.** VP9 decodes through
  `VTDecompressionSession` once `VTRegisterSupplementalVideoDecoderIfAvailable(kCMVideoCodecType_VP9)`
  has been called (before it, `VTIsHardwareDecodeSupported` says no). The session reports
  `UsingHardwareAcceleratedVideoDecoder = true`. No libvpx FFI crate is needed. The ffmpeg pipe stays
  the Linux decoder and the macOS fallback when the register call leaves VP9 unsupported (an older
  Mac or macOS; see "Not measured").
- **GOP: keep 2 s** (`-g 60` at the recorder's 30 fps), as the design has it. With VideoToolbox a
  2 s GOP seeks in p95 74 ms at full size and 22 ms at 1280; a 1 s GOP halves that but costs file
  size (not measured here: the synthetic clip says nothing about real screens; the size benchmark measures it).
- **Proposed seek threshold** (the issue set none): **p95 click-to-decoded-frame under 100 ms**,
  every configuration, measured as below. VideoToolbox passes everywhere. The ffmpeg pipe (a process
  per seek) passes at 1280 but not at full-size VP9 (p95 116 ms at 1 s, 174 ms at 2 s): on Linux the
  player should keep the pipe's process and the decoded GOP warm, or full-size recordings will feel
  slow to scrub.
- **ffmpeg: simee uses the host's own, optional** (owner decision, 2026-11-30; `docs/design/record-playback.md`,
  `sim_core::ffmpeg`, [#1047](https://github.com/auto-mobile-oss/simee/issues/1047)). It neither downloads nor ships one, so the
  mirroring and pinning plan this spike first proposed (CI-built LGPL macOS build,
  [#1076](https://github.com/auto-mobile-oss/simee/issues/1076), mirrored Linux assets) is not taken; the survey below is kept as
  the record of what was checked.

## Seek and throughput (VideoToolbox)

Machine: MacBook Pro, Apple M3 Max (16 cores), macOS 26.6.2, AC power, 2026-11-30. **Smoke, not
publishable:** the quiet-host gate refused (1-minute load 9.5–10.5 against a limit of 8.0; several
simulators and an emulator running on other lanes), so these are upper bounds on a loaded host.

Media: 60 s of `testsrc2` at 30 fps (1800 frames), far busier than a device screen (every pixel
moves), so decode costs are conservative. "1280" is 570×1280 (the recorder's `max_size` 1280 on a
portrait phone), "full" is 1080×2424 (a Pixel 9). H.264: libx264 `-preset veryfast -crf 23 -bf 0`.
VP9: libvpx-vp9 with the design's `size` flags, single pass (`-b:v 0 -crf 36 -deadline good
-cpu-used 5 -row-mt 1 -tune-content screen -auto-alt-ref 0`). Fixed GOP, no scene-cut keyframes.

A seek is: a random target frame, decode from the keyframe at or before it through it on one
persistent session (the player's decoder thread), timed from the first submit to the last callback.
Frames are already in memory (no demux or disk read) and come out in the decoder's native format (no
conversion or upload). 200 seeks, 3 rounds (seeds 1–3); the table shows the median round's p50/p95
and the worst round's max. Throughput is every frame in order, the second of two passes; 4x playback
of a 30 fps recording needs 120 fps.

| Codec | Size | GOP | Seek p50 ms | Seek p95 ms | Max ms | Decode fps | 4x of 30 fps |
| --- | --- | --- | --- | --- | --- | --- | --- |
| H.264 | 1280 | 1 s | 2.7 | 4.6 | 6.6 | 6,950 | 58x headroom |
| H.264 | 1280 | 2 s | 4.9 | 8.4 | 9.1 | 7,060 | 59x |
| H.264 | full | 1 s | 8.6 | 14.7 | 16.0 | 2,047 | 17x |
| H.264 | full | 2 s | 15.9 | 27.8 | 30.0 | 2,088 | 17x |
| VP9 | 1280 | 1 s | 6.7 | 11.7 | 12.2 | 2,574 | 21x |
| VP9 | 1280 | 2 s | 12.4 | 22.0 | 23.6 | 2,606 | 22x |
| VP9 | full | 1 s | 21.7 | 38.6 | 40.1 | 760 | 6.3x |
| VP9 | full | 2 s | 41.4 | 73.7 | 78.9 | 767 | 6.4x |

Seek time is linear in the frames decoded (about 15 per seek at 1 s, 31 at 2 s): VP9 full size costs
about 1.3 ms a frame, H.264 full size about 0.5 ms.

## Seek through the ffmpeg pipe

One `ffmpeg -ss T -i F -frames:v 1 -f rawvideo -pix_fmt bgra pipe:1` per seek (spawn, open, seek by
the container index, decode to the target, convert, exit); the WebM for VP9, the MP4 for H.264. Same
host and load; 200 seeks, one round. ffmpeg 9.1 (Homebrew's build, GPL, used only to time decode:
the native `vp9` and `h264` decoders it runs are the LGPL ones an LGPL build has).

| Codec | Size | GOP | Seek p50 ms | Seek p95 ms |
| --- | --- | --- | --- | --- |
| H.264 | 1280 | 1 s | 38.0 | 40.1 |
| H.264 | 1280 | 2 s | 40.1 | 43.6 |
| H.264 | full | 1 s | 59.1 | 66.2 |
| H.264 | full | 2 s | 67.6 | 89.8 |
| VP9 | 1280 | 1 s | 51.5 | 56.7 |
| VP9 | 1280 | 2 s | 68.4 | 74.9 |
| VP9 | full | 1 s | 102.5 | 116.0 |
| VP9 | full | 2 s | 146.8 | 174.3 |

## Reproduce

```bash
# media (any ffmpeg with libx264 and libvpx; per size in 570x1280 1080x2424, per g in 30 60)
ffmpeg -f lavfi -i testsrc2=size=$size:rate=30:duration=60 -pix_fmt yuv420p -c:v libx264 \
  -preset veryfast -crf 23 -bf 0 -g $g -keyint_min $g -sc_threshold 0 -x264-params aud=1 h.mp4
ffmpeg -i h.mp4 -c copy -bsf:v h264_mp4toannexb -f h264 h.h264
ffmpeg -f lavfi -i testsrc2=size=$size:rate=30:duration=60 -pix_fmt yuv420p -color_primaries bt709 \
  -color_trc bt709 -colorspace bt709 -c:v libvpx-vp9 -b:v 0 -crf 36 -deadline good -cpu-used 5 \
  -row-mt 1 -tune-content screen -g $g -keyint_min $g -auto-alt-ref 0 v.webm
ffmpeg -i v.webm -c copy -f ivf v.ivf
# VideoToolbox
cargo run -p simee-coresim --release --example vt_seek -- probe
cargo run -p simee-coresim --release --example vt_seek -- bench v.ivf 200 1   # seeds 1, 2, 3
# ffmpeg pipe: one `ffmpeg -ss T -i v.webm -frames:v 1 -an -f rawvideo -pix_fmt bgra pipe:1`
# per seek, T uniform in [0, 59.9), 200 seeks, timed around the process
```

The example reads VP9 from IVF (the WebM's frames, remuxed unchanged) with a hand-written `vpcC`
(profile 0, 8-bit 4:2:0, BT.709) in the format description, and H.264 from Annex B split on access
unit delimiters, so it needs no demuxer. The product will read the WebM itself (`sim_recording::webm`, #1046) and
builds `vpcC` from its `CodecPrivate` and the stream.

## Not measured

- An M1 Mac and macOS 14 (the issue's other hosts): VP9 decode there is unchecked; the M1 has no VP9
  hardware block, so expect Apple's software decoder (slower than the table) or no decoder at all.
  The decoder issue checks `VTIsHardwareDecodeSupported` after the register call at startup and
  falls back to the ffmpeg pipe.
- A quiet host (the gate refused; see above), and real device screen recordings: both would lower
  the numbers.
- Seek through a persistent ffmpeg pipe (restart on seek is what was timed) and on Linux.

## ffmpeg per host (survey; superseded by the host's own ffmpeg)

This survey fed the plan to provision a pinned, LGPL-only ffmpeg. That plan was dropped for the user's own
install (see "Decision"), so the table says what exists, not what simee does.

Checked 2026-11-30 from each project's build scripts and release pages; nothing was downloaded, so
`-buildconf` / `-encoders` of the chosen Linux assets must be checked once on the first fetch.

| Host | Source | License verdict | Size | Pinnable |
| --- | --- | --- | --- | --- |
| Linux x86_64 | [FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds) (formerly BtbN), `ffmpeg-n9.1-…-linux64-lgpl-9.1.tar.xz` | LGPLv3: `variants/defaults-lgpl.sh` is `--enable-version3`, no gpl/nonfree; `50-libvpx.sh`, `50-libopus.sh` add libvpx and libopus; x264 is skipped for lgpl; ships `COPYING.LGPLv3` | 58.7 MB (n9.1, 2026-11-30); n9.0.2 was 136 MB | Yes, with care: `autobuild-YYYY-MM-DD-HH-MM` assets carry a GitHub sha256 digest and `checksums.sha256`, but daily tags are deleted after 14 days and month-end tags after 2 years; never `latest`. Mirror the asset to a simee release and pin that |
| Linux arm64 | Same, `…-linuxarm64-lgpl-9.1.tar.xz` | LGPLv3 (same) | 50.4 MB | Same |
| macOS arm64 | **None to download.** Build from `https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz` (+ `.asc`) in CI ([#1076](https://github.com/auto-mobile-oss/simee/issues/1076)). conda-forge's `osx-arm64/ffmpeg-9.1.0-lgpl_*.conda` is LGPL-2.1+ (`--disable-gpl`, libvpx, libopus) and immutable with a sha256 in repodata, but is a shared build with ~43 dependency packages, not one binary | Our build: LGPL (v3 with `--enable-version3`) | Unmeasured (conda package 11.5 MB plus dependencies) | Yes for our release asset |
| macOS x86_64 | Same as macOS arm64 (conda `osx-64/…lgpl_*.conda`, 12.4 MB) | Same | Same | Same |

Rejected: Homebrew `ffmpeg` (GPL-3.0-or-later, x264/x265; the local one shows `--enable-gpl`),
evermeet.cx (`--enable-gpl`, Intel only), osxexperts.net (`--enable-gpl`, unversioned URLs), Martin
Riedl's builds (immutable URLs with `.sha256`, but x264/x265 so `--enable-gpl`; his build script can
skip them if run ourselves), John Van Sickle (GPLv3), eugeneware/ffmpeg-static (repackages those),
ffbinaries (no arm64 macOS, 6.1, undocumented), jellyfin-ffmpeg (gpl variants only), Debian/Ubuntu
packages (`--enable-gpl`).

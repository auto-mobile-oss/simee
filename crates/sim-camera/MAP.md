# crates/sim-camera: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Camera sources for devices: the host's cameras, virtual cameras, files, synthetic patterns and other devices' screens, under one source id scheme.

- `av1.rs` (AV1 for `video:` files on Linux: `re_rav1d` behind the `VideoDecoder` trait, one picture out per temporal unit fed)
- `avc.rs` (H.264 for `video:` files on Linux: OpenH264 behind `VideoDecoder`, buffering B-frames so pictures come out in display order)
- `avf.rs` (AVFoundation capture (macOS; `unsafe`))
- `catalog.rs` (lists the host's cameras and the synthetic sources, without needing the camera permission)
- `convert.rs` (camera pixel formats to BGRA: YUYV, NV12, I420 and Motion JPEG (often without its Huffman tables))
- `device.rs` (`device:<udid or name>[:x,y,w,h]`, another device's live screen as a camera, cropped and scaled per subscriber; the readers live in `sim-api`)
- `draw.rs` (drawing for the synthetic sources: a BGRA canvas, filled rectangles, colors by name or hex, text in an 8x8 bitmap font)
- `error.rs` (the crate's error type: every failure names what was asked for and, where there is one, the fix)
- `feed.rs` (the camera feed: one device camera's linked source served over a socket to the iOS capture shim and to emu's `feed:` source)
- `frame.rs` (frames as sources produce them: shared BGRA or planar 4:2:0 YUV behind an `Arc`, converted to BGRA only when a consumer asks)
- `hevc.rs` (HEVC for `video:` files on Linux: `rust_h265` behind `VideoDecoder`, each access unit closed by a delimiter so its picture is done when fed)
- `hotplug.rs` (host camera hot-plug (inotify, AVFoundation, device notifications) debounced into `Event`s on the hub's stream)
- `hub.rs` (the hub that shares one source among the devices linked to it)
- `id.rs` (source ids (`webcam:`, `pattern:`, `qr:`, `text:`, `image:`, `video:`, `solid:`, `device:`, `feed:`) and how a webcam query finds its camera)
- `link.rs` (what the camera feed runs over: a Unix socket, or an owner-only named pipe on Windows (`sim_winpipe::pipe`), and the pipe's name from a device directory)
- `mf.rs` (Windows Media Foundation capture, device notifications and the camera privacy keys (`unsafe`; its format choice and frame handling are pure and tested on every host))
- `movie.rs` (`video:<path>` on Linux: the first video track demuxed by `mp4.rs` and decoded by the codec modules, played by the looping `Player`)
- `mp4.rs` (a demuxer for an MP4 or MOV's first video track: sample table and fragment runs read into one entry per frame, with untrusted-input limits)
- `mp4/` (`build.rs` writes movies for tests box by box: any sample entry, sample table, matrix, `moov` placement and fragments)
- `select.rs` (picking a camera mode for a request (nearest size, then rate, then cheapest format), shared by V4L2 and AVFoundation)
- `source.rs` (the `Source` trait every camera source implements and the opener that turns a source id into one)
- `stream.rs` (streaming V4L2 capture over mmap buffers behind a `Device` trait, so the loop runs against a fake in tests)
- `synth.rs` (synthetic sources with no hardware: the test card, solid colors, text, QR codes and images, drawn once per size and shared)
- `tcc.rs` (the host camera permission: macOS TCC status of the responsible app (read-only unless asked), and Linux device node access)
- `v4l2.rs` (Linux V4L2 capture (`unsafe` ioctls))
- `video.rs` (`video:` playback timeline: each tick shows the frame the file shows at that moment, looped at the file's own rate, with the decoder behind `Decode`)
- `vp9.rs` (VP9 for `video:` files on Linux: `rusty_vp9` behind `VideoDecoder`, one picture shown per sample or superframe)
- `yuv.rs` (planar 4:2:0 pictures (NV12, I420) and their scaling and conversion to BGRA in either matrix and range)

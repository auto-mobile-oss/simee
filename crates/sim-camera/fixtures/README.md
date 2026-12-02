# Test fixtures

- `red-16x16.jpg`: a 16x16 red JPEG, for the Motion JPEG decoder and `image:`.
- `clip-64x48.mp4`: eight 64x48 frames at 10 fps, encoded by OpenH264 (the decoder these tests
  exercise), with a keyframe at frames 0 and 4. Made again by
  `cargo test -p simee-camera --features openh264 write_the_h264_fixture -- --ignored`.
- `clip-x264-64x48.mp4`: the same eight frames from another encoder and another muxer: ffmpeg's
  libx264, Main profile with B-frames (so frames are stored out of display order and the file
  carries an edit list), keyframes at frames 0 and 4. 2 KB. Frame `i` is red, green, blue, white
  (repeating) over its top half and gray (128) over its bottom half. Made with ffmpeg 4.4:

  ```sh
  python3 -I -c '
  import sys
  cols = [(255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 255)]
  for i in range(8):
      sys.stdout.buffer.write(bytes(cols[i % 4]) * 64 * 24 + bytes([128] * 3) * 64 * 24)
  ' > frames.rgb
  ffmpeg -f rawvideo -pix_fmt rgb24 -s 64x48 -r 10 -i frames.rgb \
    -c:v libx264 -profile:v main -pix_fmt yuv420p \
    -x264-params bframes=2:keyint=4:min-keyint=4:scenecut=0:b-adapt=0 \
    -crf 18 -movflags +faststart -an clip-x264-64x48.mp4
  ```

The clips below are the same eight frames (`frames.rgb` above), made with ffmpeg 7.0.2 (a static
build with libx265, libvpx and libaom), for the decoders behind the `hevc`, `vp9` and `av1`
features and for movie fragments. Sizes are as checked in.

- `clip-hevc-64x48.mp4` (3.7 KB): HEVC Main with B-frames (stored out of display order, with
  an edit list for the delay), keyframes at frames 0 and 4.
- `clip-hevc10-64x48.mp4` (3.6 KB): HEVC Main 10 with no B-frames but an edit list, so the
  10-bit path and a decoder that holds pictures back are both exercised.
- `clip-vp9-64x48.mp4` (1.2 KB): VP9 profile 0, a keyframe every 4 frames.
- `clip-av1-64x48.mp4` (1.3 KB): AV1, a keyframe every 4 frames, the sequence header in `av1C`.
- `clip-mjpeg-frag-64x48.mov` (3.2 KB): Motion JPEG in a fragmented MOV: an empty header and
  three movie fragments.
- `clip-x264-frag-64x48.mp4` (2.3 KB): libx264 with B-frames in a fragmented MP4, a fragment
  for each keyframe.

```sh
IN="-f rawvideo -pix_fmt rgb24 -s 64x48 -r 10 -i frames.rgb"
ffmpeg $IN -c:v libx265 -tag:v hvc1 -pix_fmt yuv420p \
  -x265-params bframes=2:keyint=4:min-keyint=4:scenecut=0:b-adapt=0:log-level=error \
  -crf 18 -movflags +faststart -an clip-hevc-64x48.mp4
ffmpeg $IN -c:v libx265 -tag:v hvc1 -pix_fmt yuv420p10le \
  -x265-params keyint=4:min-keyint=4:scenecut=0:log-level=error -crf 18 -an clip-hevc10-64x48.mp4
ffmpeg $IN -c:v libvpx-vp9 -pix_fmt yuv420p -g 4 -crf 18 -b:v 0 -movflags +faststart -an clip-vp9-64x48.mp4
ffmpeg $IN -c:v libaom-av1 -pix_fmt yuv420p -g 4 -crf 18 -b:v 0 -cpu-used 8 -movflags +faststart \
  -an clip-av1-64x48.mp4
ffmpeg $IN -c:v mjpeg -pix_fmt yuvj420p -q:v 3 -f mov \
  -movflags +empty_moov+default_base_moof -frag_duration 250000 -an clip-mjpeg-frag-64x48.mov
ffmpeg $IN -c:v libx264 -profile:v main -pix_fmt yuv420p \
  -x264-params bframes=2:keyint=4:min-keyint=4:scenecut=0:b-adapt=0 -crf 18 \
  -movflags +frag_keyframe+empty_moov+default_base_moof -an clip-x264-frag-64x48.mp4
```

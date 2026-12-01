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

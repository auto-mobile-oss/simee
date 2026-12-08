---
kind: added
---
Desktop headless video without ffmpeg (#2164): `--video out.mp4` encodes in process with simee's own H.264 encoder when ffmpeg isn't on the PATH (or with `--video-encoder simee`), each frame stamped with its virtual time; with ffmpeg present, runs behave as before.

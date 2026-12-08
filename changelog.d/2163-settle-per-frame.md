---
kind: fixed
---
Desktop headless captures (#2163): `--video`, `--frames`, `--out` and `--strip` wait for each frame's content before capturing it, so frame N of a recording's playback shows time N and two runs of the same script give identical frames.

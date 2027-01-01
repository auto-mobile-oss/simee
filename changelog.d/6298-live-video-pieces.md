---
kind: added
---
A recording started with `video: {transcode: "off"}` can have its video copied while it still records: `recording_files` lists each 2 s segment as `sealed`, with its size and SHA-256, as soon as it is closed, and nothing replaces it later. The manifest's `video.pictures` is kept current for such a recording, so a copy knows which screen of a foldable each segment shows. With any other transcode setting the video is still listed once, in its final form. (#6298)

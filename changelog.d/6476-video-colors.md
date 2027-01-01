---
kind: fixed
---
Recordings, exports and streams say how their colors are to be read: BT.709, limited range, sRGB's curve, in the H.264, the MP4 and the WebM, on macOS and Linux. A Mac's recordings said nothing, so ffmpeg and most players showed them as BT.601, and `recording_frame`, the WebM transcode and the desktop's ffmpeg player did too: a red of 255 came out as 235. Recordings made before show right colors in simee, and so do the WebM and MP4 files exported from them. `docs/recording-format.md` "Colors" has the measurements behind the choice and what a video doesn't keep. (#6476)

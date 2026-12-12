---
kind: added
---
`record_start` and `record_stop` take `backend: auto|native|stock` on Android (#3436). Stock records with `adb shell screenrecord --bit-rate <b> --size <WxH> --time-limit 180`, starts the next file when one reaches its limit, and on `record_stop` sends it SIGINT (so it finalizes), pulls the files and cuts them with the host's ffmpeg into the 2 s fMP4 segments the native path writes, so `record_status`, `recording_frame` and the exporters read both alike. `auto` falls back to it on an emulator that has no simee display socket (the stock emulator). A recording is stopped on the path that made it; the answer says `backend_used`. The stock path has no lease, shared encoder, logs, audio or events, and without ffmpeg it answers an error naming it.

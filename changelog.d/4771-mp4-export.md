---
kind: added
---

`recording_export {format: mp4}` writes a recording as one H.264 MP4 (with AAC sound when it was recorded) that QuickTime, browsers and pull request comments play; without sound and before the transcode it needs no ffmpeg. `record_start` takes `max_duration_s`, after which the recording ends itself, and `video.quality` (`low`, `medium`, `high`) (#4771).

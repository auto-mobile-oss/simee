---
kind: fixed
---
In one server, a call on `booted` keeps its own device from being parked after a second device boots: before, the park could freeze the call midway. Calls that touch no device (`scene_describe {body}`, `device_finish {body}`, `recordings`, `camera_links`, `audio_transcribe` and others) no longer wake the one parked device or keep it from being parked, and a call with `platform: ios` no longer keeps an Android device from being parked, or the other way round (#5719).

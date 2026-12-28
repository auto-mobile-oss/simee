---
kind: added
---
A prototype can record a voice note (#4055): `audioRecorder.start`, `stop` and `cancel` work in CtrlProxy's prototypes on
Android and in `prototype_launch`'s on iOS simulators, with the level and the elapsed time in `/platform/audioRecorder`. The recording is a device media
item, so `prototype {action: media}` lists and pulls it. `prototype {action: simulate}` answers `audioRecorder.stop`
with an audio file from the host (M4A, MP3 or Ogg).

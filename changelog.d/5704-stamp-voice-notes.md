---
kind: added
---
An app made with `prototype_stamp` can record voice notes (#5704): `audioRecorder.start` asks for the microphone with Android's own dialog,
and the app can play what it recorded. Only an app whose spec asks for the `microphone` permission declares `RECORD_AUDIO`.

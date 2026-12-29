---
kind: fixed
---
`stream_start` works from the Linux release builds of `simee` and the desktop: they were built without the DTLS that WebRTC needs, so every stream was refused with "no DTLS backend in this build" (#3657).

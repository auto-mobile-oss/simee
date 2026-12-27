---
kind: added
---
`prototype {action: simulate}` answers `mediaLibrary.pick` with 1 to 64 host files and `camera.capture` with
one (PNG, JPEG, WebP, MP4 or WebM), on Android and iOS simulators (#4055). The device keeps them as media items
with their size, length and a thumbnail, EXIF orientation applied, and a spec draws one with `asset: {data:
"/pointer"}`. `prototype {action: media}` lists, pulls byte for byte, injects and removes them.

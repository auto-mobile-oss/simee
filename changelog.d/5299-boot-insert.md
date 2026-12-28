---
kind: fixed
---
iOS: on a device booted by `network_shape {inject: "boot"}`, `launch`'s `ui_trace` and `nav_reader`, `ui_updates {relaunch: true}` and prototypes get their library into the app. It was silently dropped. An app with a microphone source is refused there, with the reason, and so are a camera link, CarPlay and `drag_and_drop {icon_drags: true}`, which gave none (#5299).

---
kind: added
---
iOS prototypes open realtime channels (#4060): WebSocket and server-sent event channels, from the app itself (`via: "device"`) or through the connected host (`via: "host"`), with reconnects, sends that wait for the connection, and `simulate_prototype_platform` for `realtime.frame`. The prototype agent advertises `prototype_platform_realtime_v1` and `prototype_platform_realtime_device_v1`. An app's own channel follows its App Transport Security settings and the same address policy as its requests.

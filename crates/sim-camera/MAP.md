# crates/sim-camera: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Camera sources for devices: the host's cameras, virtual cameras, files, synthetic patterns and other devices' screens, under one source id scheme.

- `avf.rs`: AVFoundation capture (macOS; `unsafe`)
- `catalog.rs`: lists the host's cameras and the synthetic sources, without needing the camera permission
- `hub.rs`: the hub that shares one source among the devices linked to it
- `link.rs`: what the camera feed runs over: a Unix socket, or an owner-only named pipe on Windows (`sim_winpipe::pipe`), and the pipe's name from a device directory
- `mf.rs`: Windows Media Foundation capture, device notifications and the camera privacy keys (`unsafe`; its format choice and frame handling are pure and tested on every host)
- `v4l2.rs`: Linux V4L2 capture (`unsafe` ioctls)

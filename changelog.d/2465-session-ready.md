---
kind: added
---
`session_open` returns a ready device: one deadline, `timeout_s`, covers creating it, booting it,
its first answer and installing the requirement's `apps` (paths to install, or ids that must be
there), and an open that passes it is refused and gives the device back. When nothing matches, it
creates a device. `os` in a requirement now matches a device by its runtime's release. (#2465)

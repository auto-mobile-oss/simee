---
kind: added
---
`ctrlproxy` on iOS simulators (#2458): `ctrlproxy {device, action: install|start|status|stop, xctestrun}` installs CtrlProxy's XCTest runner (built by `scripts/ondevice-build.sh ios`) and its host app, starts it with `xcodebuild test-without-building` on its own host port (the first free one from 8765), waits for its `/health` to name the device, and reads or stops it; `backend: native` installs through CoreSimulator and `backend: stock` through `simctl install`. CLI: `simee ctrlproxy <device> [action] --xctestrun <path>`.

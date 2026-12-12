---
kind: added
---
`prototype` on Android (#3330): `prototype {device, action: show|patch|dismiss|status|inspect|await_event}` shows a prototype spec on the device through CtrlProxy's WebSocket, patches it, dismisses it and reads its taps and inputs. A spec is validated before anything is sent, every landed show and patch is kept as a revision, and a patch built on a stale revision is refused on the host. `backend: stock` answers unsupported (adb has no command for a prototype) and iOS waits for its agent (#2528). CLI: `simee prototype <device> <action>`.

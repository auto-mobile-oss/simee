---
kind: added
---
`system_alert` on Android (#3433): `system_alert {device, press?: accept|deny|<label>}` reports the system alert on top of the screen (an ANR or crash dialog, a permission prompt, any `AlertDialog`: its kind, title and buttons, or `alert: null`) and, with `press`, presses the button `sim_core::system_alert::pick` chooses. `backend: native` presses with `act click` on the button's node and `backend: stock` reads `uiautomator dump` and taps its bounds with `input tap`; an ANR of a system process is only ever answered with Wait. CLI: `simee system-alert <device> [--press accept|deny|<label>]`. iOS answers unsupported until #2449.

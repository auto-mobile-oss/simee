---
kind: added
---

The host stays awake while a device is leased, streamed or recorded: `simee serve`, `simee mcp` and the desktop hold off idle sleep (never the display's) with `caffeinate` on macOS and `systemd-inhibit` on Linux. `farm_status` reports `sleep_hold`, and `farm_ceiling {sleep_hold: "never"}` turns it off.

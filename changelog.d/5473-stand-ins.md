---
kind: added
---
`stand_ins` (`simee stand-ins <device>`, #5473) lists what an Android device's apps used that the device only stands in for or lacks: Google Play services or a Play Store the image doesn't have, a system service it doesn't run, an emulator's camera. Each app and feature is listed once per boot, with the log line that shows it, and `crash_reports` repeats a crashed app's under the report's first line.

---
kind: added
---
Two backends per device capability (#2428): the methods that have both a stock-tool path (`adb`, `xcrun simctl`) and simee's native path take `backend: auto|native|stock`, the result says which ran (`backend_used`, and `fallback_reason` after a fallback), and `help` lists each method's paths per platform, with `missing` where one isn't built yet.

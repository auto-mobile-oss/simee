---
kind: added
---
Android `observe` says why a window has no tree (#4468): the window's `incomplete` (`null_root`, `read_failed`) and, in the AutoMobile view, the frame's `incomplete` (`active_window_null_root`, `app_window_null_root`, `no_app_window_root`). `supplement: true` merges the nodes of a `uiautomator dump` that the reader didn't read into that window, coordinate-only, and says what it did in `supplement`.

---
kind: fixed
---
Android reader P3s (#4565, #4571): `locale`'s `restart_ms` is timed from the framework restart command, so the UI server's stop that runs while the framework restarts is inside it (it was subtracted, which read short by the whole stop); the display listener takes each display's size and rotation when it registers, so the first change event on a display that never turned no longer drops `rotation`; a late `getWindowsOnAllDisplays` result (API 30 to 32) is recycled; a tap isn't moved or refused under the bars for any window of a package that starts with `com.android.systemui` (it was the exact package), as AutoMobile's rule has it; and stale text about the reader's `incomplete` and `truncation` reasons is corrected.

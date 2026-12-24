---
kind: added
---
`startup_time` on Android can start a named `activity`, compile the app first (`compilation`), empty the page cache before
each cold start (`drop_caches`) and time each start to the app's `reportFullyDrawn()` (`fully_drawn`) (#166).

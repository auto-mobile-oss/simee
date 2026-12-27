---
kind: added
---
`frame_stats` answers `fps_moving`, the frames a second an app drew while something moved, on Android and iOS: idle time of 250 ms or
more between frames is left out and counted in `idle_gaps`. `refresh_hz` beside it is the display's rate.

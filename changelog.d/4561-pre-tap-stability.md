---
kind: added
---
`plan_run`: `preTapStability: true` on an Android `tapOn` (#4561) reads the element again until two reads in a row agree on its bounds (3 px), within 2.5 s and 8 reads (10 s and 32 while a loading indicator shows), then taps the visible part of the node in the last frame; a target that vanishes, is covered or never holds still fails the step and sends no tap. iOS and a tap at `x`, `y` ignore the key, as AutoMobile does.

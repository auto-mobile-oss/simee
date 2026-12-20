---
kind: fixed
---
An open `watch` on an Android device keeps delivering after the framework restarts (#4524), as `locale` does when it changes the language: it used to end with `the UI server didn't come back after the framework restarted: ... DeadObjectException` and no frame. The watch now asks for the UI server again, on the new system_server, for as long as a start takes (the device's start budget plus 40 s) while the framework is still coming up, and does not give a window-less frame as the screen. The first frame after the gap is a whole frame under `reset: true`. A device that is gone, or a framework that doesn't come back in time, ends the watch with the reason; a cancel or `observe_stop` in the gap ends it at once.

---
kind: added
---
The web player's engine (`player/js`): it plays a recording in a page straight from its folder, H.264 segments or VP9 WebM by byte ranges, with the timeline, both screens of a foldable, seeking, single frames, loops and keys, also while the recording is still being made. It comes as `mountPlayer`, a `<simee-player>` element and React hooks, and works under a Content-Security-Policy without inline styles or `eval`. The picture is flat so far; it is not published yet. (#6293)

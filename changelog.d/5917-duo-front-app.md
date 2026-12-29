---
kind: fixed
---
`observe` on an unfolded iPhone Duo includes the app in front again; its window was left out, so no app was in front for `scope.focus` and taps by selector found only the home screen. Such a tap is also no longer refused because of the home screen icons of the dark outer screen, and right after a launch it waits for the home screen to leave (#5917).

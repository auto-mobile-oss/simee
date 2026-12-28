---
kind: fixed
---
iPad `observe`, `foreground` and `act` in Windowed Apps, Split View and Stage Manager (#4451): the
focused app comes first and has the focus, each window's boxes are where the window is on screen
(they started at the screen's corner), and what the focused window covers is left out of the windows
behind it. On every device turned to landscape or upside down, SpringBoard's elements (home screen
icons, the Dock, the status bar, permission prompts) now have boxes where they show, so a tap at
them lands. An `observe` no longer takes 8 s each time while a system view service on screen gives
no answer: only the first one waits.

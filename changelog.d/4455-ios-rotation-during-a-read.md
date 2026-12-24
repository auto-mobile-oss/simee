---
kind: fixed
---
iOS `observe`, `watch` and `act` during a rotation (#4455): the interface's orientation is read before
and after the windows, and a read it changed under is made again, so a frame no longer pairs new
boxes with the old `rotation`. `watch` now sends a frame for every rotation; it missed the ones where
the app posted no accessibility notification, and those from one landscape to the other.

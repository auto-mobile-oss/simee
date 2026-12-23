---
kind: fixed
---
Android stock path (#4502): a tap keeps off the on-screen keyboard, as on the native path. A stock `observe` frame lists the keyboard as a `keyboard` window with its box, read from the window manager dump the frame already carries (API 30 and later), so `act backend:stock` and `plan_run` on a stock read tap the part of a node above the keyboard and refuse a node wholly under it, naming the keyboard, instead of pressing a key.

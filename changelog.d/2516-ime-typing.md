---
kind: added
---
`type` on Android takes `mode: ime`, which commits text through CtrlProxy's input method as a soft
keyboard does, and `mode: ime_keys` (#2516). `keyboard_profiles` lists the keyboards it can type like
(Gboard, Samsung) and sets one.

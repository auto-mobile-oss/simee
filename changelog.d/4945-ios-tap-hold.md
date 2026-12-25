---
kind: fixed
---
iOS `tap` holds the touch for 40 ms instead of 10 ms. A `UISwitch` ignores a touch that begins and
ends within one display frame, so on a busy Mac about half the taps on a switch did nothing while
`tap` and plan steps reported success. `hold_ms` still sets any other length.

---
kind: added
---
Options AutoMobile had and simee lacked (#4785). An ambiguous device error lists the devices to
choose from (id, name, platform, state). `tap` and `swipe` take `coordinate_space` (`normalized`
or `percent`). `logs` takes `since_last_action`, and several comma-separated tags on Android.
`port_reverse {probe}` says whether something on the host answers. `status_bar` on Android takes
`hide_notifications`. `stylus` draws through `points` on both platforms and takes `tilt` on
Android 11+, and `pointer` there is a mouse hover. `biometric` has `status` on both platforms and
`unenroll` on Android, which removes every fingerprint. `fold` takes `rear-display` where the
device's states offer it, and `rotary` turns and presses an Android Automotive device's rotary
controller.
`type`, `key`, `button`, `drag_and_drop`, `drag_path`, `pinch` and `multi_touch` take
`system_alerts` as `tap` and `swipe` do, and a device's `system_alert_policy` now applies to them.
`observe {suggest: N}` adds the N likeliest actions on the screen, best first, each as the `tap` or
`swipe` that does it (AutoMobile's `identifyInteractions`; `simee observe --suggest N`).

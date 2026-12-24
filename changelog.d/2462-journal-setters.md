---
kind: added
---
The end of a device lease also puts back what `locale`, `status_bar`, `network_shape`, `privacy` and
`app_links` changed on both platforms, and `system` and `display_profile` on Android. `journal` says why
`location` can't be put back: no platform tells which one was set (#2462).

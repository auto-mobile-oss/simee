---
kind: changed
---
`defaults_write` stays (#4444): the removal announced for the next release is withdrawn. It is the only method that writes device-wide iOS defaults domains (`NSGlobalDomain`, `com.apple.*`), which `prefs_write` can't reach, so its reply no longer carries a deprecation warning and its help says it is for device-wide domains and `prefs_write` for an app's own preferences. `defaults_read` is still deprecated.

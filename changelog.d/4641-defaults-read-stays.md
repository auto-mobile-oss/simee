---
kind: changed
---
`defaults_read` stays (#4641), as `defaults_write` did (#4444): the removal announced for the next release is withdrawn, so its reply carries no deprecation warning and `simee` prints none. It reads any domain on the device (`NSGlobalDomain`, `com.apple.*`, an app's); `prefs_read` is for one app's own preferences and gets no device-wide mode. No method is deprecated now.

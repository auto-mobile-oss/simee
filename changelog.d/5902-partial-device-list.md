---
kind: added
---
`devices_partial` and `runtimes_partial` list the platform that answers when the other doesn't, as `{devices, missing}` and `{runtimes, missing}`. `simee list` and `simee runtimes` print what there is, say on stderr which platform is missing and why, and exit 1 (with `--json`, that object in place of the array). An AVD or system images folder that exists and can't be read is now an error instead of an empty list. `devices` for Android alone no longer waits for the simulator service to read the links, unless an Android device is linked with a simulator (#5902).

---
kind: fixed
---
The first iOS `session_open` in a new `SIMEE_NAMESPACE` makes the namespace's device set and a device in it (#5505),
instead of failing because the set doesn't exist. A set named with `SIMEE_IOS_DEVICE_SET` must still exist.

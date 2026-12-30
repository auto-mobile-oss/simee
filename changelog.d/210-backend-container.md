---
kind: added
---
`emu -backend container` on Linux, experimental (#210): Android 15 in a container on the host's kernel, as an
unprivileged user and with no virtual machine, for hosts with binder and no usable KVM. adb, apps and the network work;
simee's window, sensors, modem and camera don't. `emu -backend container -accel-check` says what a host lacks for it.

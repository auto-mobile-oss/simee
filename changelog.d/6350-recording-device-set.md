---
kind: fixed
---
Recording a simulator in a device set of its own (`--set`, `SIMEE_IOS_DEVICE_SET`, a namespace's) has its
logs: the log reader looked for the simulator in the default set and the recording warned `no device
matches`. The same goes for a recording's frame samples and `perf_watch`'s when a call names the set, and
for a record call that another simee process, the one recording the device, answers.

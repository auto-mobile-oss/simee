---
kind: fixed
---
In a namespace (or a `SIMEE_IOS_DEVICE_SET`) whose iOS device set nothing has made yet, `runtimes`, `device_types`,
`devices` and `farm_status` answer instead of failing, and don't make it (#6025). In a new
namespace, `shutdown_all` stops the Android devices, and a call finds one by `booted` or its display name.

---
kind: added
---
iOS `network_shape {bundle_id}` shapes one app: offline, slow, lossy or failing, while the rest of the device stays online. `network_state` names the app. `inject: true` on a device whose processes have the shaper from their boot no longer fails with "setenv didn't take".

---
kind: added
---
`fault {kind: kill_profile}` on Android has AutoMobile's 21 recipes for what vendors' battery managers do to an app, up
from 4: app ops, revoked permissions, the battery, another app or a dark screen, and a force-stop, each put back by
`on: false` or `reset`. `fault_state {profiles: true}` lists them with their evidence (#2514).

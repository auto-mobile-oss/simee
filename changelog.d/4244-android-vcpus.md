---
kind: added
---
`farm_ceiling` takes `android_vcpus`: at most that many vCPUs asked for by the running Android devices together. A boot past it is held or refused like one past the other caps, and `farm_status` lists the budget's use (#4244).

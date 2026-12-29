---
kind: changed
---
`boot --profile slim` turns off three more iOS daemons, for the Apple Account, iCloud subscription features and Screen Time's restrictions (#2735): about 40 MB less per device on iOS 26.5 and 26 MB on 27.2 (measured on a busy Mac). Sign in to an Apple Account, or test the ManagedSettings framework, on a device booted without `slim`.

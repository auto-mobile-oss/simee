---
kind: added
---
The prototype template app (`prototype-app-shell`) and ProtoViewer, the standalone app that opens saved prototypes, are imported from AutoMobile into `ondevice/android` (#2527), without ProtoViewer's agent. `scripts/ondevice-build.sh` builds their debug APKs and runs their unit tests. Opening a saved prototype on an AVD is not yet verified.

---
kind: fixed
---
iOS `network_shape {offline: true}` now looks like airplane mode to an injected app: `NWPathMonitor` says `unsatisfied` and URLSession fails with -1009 instead of -1003 or -1004. When the network is back, monitors, `NWConnection`s and requests that wait for connectivity all recover; those requests used to hang.

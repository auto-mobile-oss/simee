---
kind: fixed
---
`prototype` on host ART always says why the app ended when it ends during a call. Before, an app that died after it had taken the request was only reported as a lost connection, with advice that didn't fit (#5769).

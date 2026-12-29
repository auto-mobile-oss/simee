---
kind: changed
---
`host_app` starts an app faster from its second run on (#5702): Android's runtime checks every byte of the app's code once,
as when a phone installs it, and not again at each start. A copy that changed since is checked again.

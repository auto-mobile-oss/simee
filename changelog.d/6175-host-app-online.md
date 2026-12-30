---
kind: added
---
`host_app` without its sandbox (`sandbox: false`, for your own apps) runs an Android app on a phone that is on Wi-Fi: it is told so, and its TCP, UDP and name lookups are the host's. `network: false` keeps it in flight mode. HTTPS isn't there yet (#6175).

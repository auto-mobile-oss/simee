---
kind: fixed
---
`host_app` starts apps that open a media session (#4487), TV apps among them. It now sets up the framework's modules (media,
telephony, NFC and the rest) as Android does when an app's process starts.

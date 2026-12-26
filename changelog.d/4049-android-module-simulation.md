---
kind: added
---
`prototype {action: simulate}` on Android reaches the modules that read the device: a simulated battery level, network, audio route or
location shows in the prototype and holds until you send the event with empty data, `location.request` answers with a simulated fix, and
the next biometric prompt, permission request or other platform call can be given a result or an error. Everything made this way is
marked `simulated`.

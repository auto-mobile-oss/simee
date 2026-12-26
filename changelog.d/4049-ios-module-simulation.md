---
kind: added
---
`prototype {action: simulate}` on iOS simulators reaches the modules that read the device, as on Android: a simulated battery level, power
state, network, audio route or location shows in the prototype and holds until you send the event with empty data, `location.request` answers with
a simulated fix, and the next platform call can be given a result or an error. Everything made this way is marked `simulated`.

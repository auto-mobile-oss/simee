---
kind: added
---
A device in a container has the network of simee's virtual machines (#210): the console's `network` (speed, delay, loss, failures,
flows, lookups, captures), `gsm data`, `proxy` and `redir`, `-netspeed`, `-netdelay`, `-dns-server`, `-http-proxy` and `-tcpdump` work,
and the guest reaches the host at 10.0.2.2. `passt` is no longer needed. adb keeps working while the guest is slowed down or offline.

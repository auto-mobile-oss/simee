---
kind: fixed
---
`network_shape` offline on an iOS simulator ends the TCP connections an app already has open, not
only new ones (#4102): a WebSocket reports closed and a kept-alive connection fails its next
request, usually within half a second. A rule that takes one host offline ends only that host's
connections, whether the rule was there when they opened or was added later. The shaping proxy
does the same for the connections it relays.

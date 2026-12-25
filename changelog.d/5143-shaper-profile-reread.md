---
kind: fixed
---
`network_shape {inject}`: an app with no free file descriptor when the profile changes keeps the profile it had and
picks the new one up as soon as it can open the file. Before, it lost its shaping, offline mode included, until the
next change.

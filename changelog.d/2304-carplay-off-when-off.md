---
kind: fixed
---
iOS CarPlay (#2304): `simee carplay <device> off` with CarPlay already off succeeds and no longer drives the session count negative; a device left with a negative count recovers on the next `on`.

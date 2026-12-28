---
kind: fixed
---
iOS: when a lease ends and the one-app network shaping from before it can't be put back (the app was uninstalled, or `network_inspect` is on), the lease's own shaping ends anyway, and the error says so.

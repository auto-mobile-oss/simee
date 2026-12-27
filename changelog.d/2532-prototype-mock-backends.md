---
kind: added
---
`prototype` can define mock backends: `define_backend` answers a prototype's requests, WebSockets and event streams at `https://<id>.mock.automobile.invalid` from a JSON definition (collections, routes, faults, rooms, broadcasts, actors) with no server and no network, on Android and iOS. `backend_log` shows what it saw, `publish` speaks to a room, and `show` takes `mock_backends`.

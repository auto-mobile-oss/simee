---
kind: added
---
`session_watch` is a feed of what happens to broker sessions (opened, closed, lapsed, device_lost, recovered), read by cursor with a long poll; `simee session-watch` prints it and MCP clients can subscribe to `simee://sessions` (#5461). A session whose emulator exits without being stopped now ends as `device_lost`; before, it stayed open until its idle window passed.

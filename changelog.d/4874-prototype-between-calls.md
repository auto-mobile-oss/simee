---
kind: fixed
---
`prototype` remembers what is shown between calls through `simee mcp`, so `patch`, `status`, `await_event` and `dismiss` find it, and a patch can run while another call waits for an event (#4874).

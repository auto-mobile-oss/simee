---
kind: added
---
`simee recording motion <before> <after>` compares how the content moved in two recordings of the same steps, and fails when a step moved differently: a list that lags the finger, or content that jumps where it used to follow the keyboard, though every step ends on the same screen. API and MCP: `recording_motion`. (#6418)

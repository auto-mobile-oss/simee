---
kind: added
---
Your own rows on a recording's timeline: `record_track_append` (`simee record track`) adds an agent's messages and tool calls, a test's steps or an app's log to a running recording, and `recording_track_import` (`simee recording import-track`) adds a whole track to a finished one, by its own time or by the wall clock. Values you mark `secret` are never written. Reading and exporting these tracks comes later. (#6296)

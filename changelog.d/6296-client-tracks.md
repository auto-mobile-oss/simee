---
kind: added
---
Your own rows on a recording's timeline: `record_track_append` (`simee record track`) adds an agent's messages and tool calls, a test's steps or an app's log to a running recording, and `recording_track_import` (`simee recording import-track`) adds a whole track to a finished one, by its own time or by the wall clock. Values you mark `secret` are never written. `recording_events` reads them back a page at a time, and `recording_export` puts them in a bundle and draws them in a Perfetto trace, with secrets redacted. More secrets are recognized in text, in logs too: in JSON inside a string, in quoted values with spaces, and in cookies and passcodes. (#6296)
